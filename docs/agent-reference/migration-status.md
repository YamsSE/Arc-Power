> Historical: describes the Electron-compatibility era; current state is tracked in docs/electron-removal-plan.md

> Wave 2 state (1.4.2): dev/mock runs are brokerless native; the Electron
> `--ui-verify` driver is replaced by the CDP driver in
> `src-tauri/tests/webview2/` (ledger:
> `docs/agent-reference/ui-verify-coverage.md`); the recording mock surface is
> deferred to Wave 2.5.
> The native advanced-overlay hub also serves the isolated `--mock` host
> (default off, inert hotkey, isolated root).
>
> Wave 3 state (1.4.2): the Electron host in `src/main` is deleted, assets moved
> to `src-tauri/resources` and shared JS to `src/shared`, and the Electron
> devDependency is removed; residual compatibility references in the
> build/launcher scripts and the deferred Wave 2.5 recording mock surface
> remain.

## Migration status
- The private A380 legacy IGCL identity diagnostic is **mock-only and
  uninvoked**: no real provider has been exercised and no hardware support is
  verified. It follows Intel's Code_Ver1.0 x64 ABI evidence: the version-0
  adapter-properties buffer is 320 bytes with a caller-owned 8-byte LUID buffer,
  and PCI properties are 64 bytes with domain/bus/device/function taken from the
  observed address (never a default domain). It does not use model names,
  ordinals or the old reserved adapter bytes as a BDF; LUID is corroboration
  only and never disambiguates a duplicate BDF. The bundled runtime's private
  property ID 5 and its 1.5x synthetic maximum are **not** accepted as a range
  witness. The diagnostic exposes no power/range fields, calls no power getter
  or setter, and establishes **no 75 W capability**; the existing 105 W legacy
  clamp and A380 apply behavior are unchanged.
- The private A380 read-only Sysman diagnostic seam is **fake-only and
  uninvoked**: no real provider or hardware verification exists. It requires
  explicitly persisted Advanced mode and full PCI identity; no domain or
  descriptor is mapped to the IGCL control. A reported current value above an
  IGCL maximum is only an apparent unmapped discrepancy, not an upper bound or
  evidence that 75 W is supported. Zero-initialized in/out descriptor values
  remain unknown when the getter cannot prove they were populated. Bounded
  repeated enumeration detects observed instability but cannot provide an
  atomic snapshot against changes between driver calls.
- Rust owns persistence (profiles, settings, layouts, stability, game/recording,
  fan-resume, window-state) plus native build/driver info, open-external, native
  file/folder dialogs, recording folder/storage/process inventory, clipboard
  CF_HDROP, capture targets, DPAPI OBS credentials, monitoring log append,
  read-only profile/catalog/stability/layout channels, read-only GPU device
  enumeration (`list-devices`) merges IGCL rows with read-only Windows
  display-class OS rows, GPU capabilities/state
  (`get-capabilities`, `get-current-settings`) including listed/advanced
  device-limits finalization, `power-limits:read`, `voltage-offset:read`,
  `vendor-info:get`, the reversible fan probe and Electron's success-only probe
  cache. All are parity-verified against Electron on a B580.
  `oc-mode-get` / `oc-mode-set` persist the scalar and per-GPU mode map natively.
  Read-only `waiver-get` uses the same eligibility, and advanced-mode acceptance
  reads/writes through the native settings store.
- Native profile documents (`profile_write.rs` / `profile_transfer.rs`) own
  `profiles-save`, `profiles-delete`, `profiles-export` and `profiles-import`:
  15-control settings sanitizer, profile/id/name identity, createdAt
  preservation, transfer envelope/plan, and compensating three-sidecar import.
  The native file-dialog transfer channels `profiles-export-file` and
  `profiles-import-file` (`profile_transfer_channels.rs`,
  `profile_transfer_files.rs`, `dialogs.rs`) accept no renderer path or
  payload, issue save/open paths from native dialogs, and are wired through
  the 189-invoke generated bridge contract, preload bridge and Profiles
  export/import buttons.
  `profiles-settings-save` is native for Phase 2 (`settings_patch.rs`): all 37
  keys are native; only unknown keys and values the tagged codec cannot reduce
  to plain JSON still delegate. Successful non-mock native saves push
  a whole `settings-cache` snapshot to the compatibility service, updating
  `NativeProfileStore._settingsCache`; `next` uses patch-aware `=== true`
  coercion for the four promoted flags, while an absent key keeps its stored
  value. `startMinimized` has no save-time effect; its consumer reads settings
  fresh at boot. Fake/fixture tested only (891 tests reported green; regenerated
  253-case differential against the real Electron handler); the live Run-key /
  logon-task write and close-to-tray behavior remain desktop gates. A dropped
  push can leave the cache one save stale until `loadSettings()`, and native
  saves skip the renderer broadcast of pill/toast preferences to the
  advanced-overlay window.
- Native driver management (`driver_monitor.rs`, `intel_driver_catalog.rs`,
  `intel_driver_download.rs`) owns all thirteen driver channels plus
  `intel-driver-download:progress`: driver observations, Intel catalog/release
  metadata, validated page-open, verified streaming download/cancel/delete,
  the read-only `intel-driver-download-active` snapshot, maintenance quiesce,
  and detached install handoff with whole-app exit.
  Downloads/installs are fixture/seam tested; live Intel download and installer
  execution remain gated. No `runas` is used. Mock runs are native brokerless;
  the Intel driver channels are unsupported in mock and fail closed, per the
  `--mock` support matrix in `docs/electron-removal-plan.md`.
- Intel LE native RGB (`intel_le_rgb.rs`) owns the five `intel-rgb-*` /
  `intel-rgb-effect-*` channels: per-zone static applies and host-streamed
  Breathe/Rainbow over USB HID. User profiles (`rgb_profile_store.rs`,
  `rgb-profiles.json` sidecar) persist staged looks in Arc Power; a
  startup profile is applied at launch and streams when effect-armed.
  Fake-transport/fake-clock tested; live apply/stream/persistence
  remain [hardware] unverified.
- Native telemetry owns renderer sampling in the Tauri host: the LHM bridge
  and mapper (`lhm_bridge.rs`), IGCL power telemetry, main and overlay lanes,
  and `telemetry-start` / `telemetry-stop` / `telemetry-latest` /
  `overlay-telemetry-start`. Samples are emitted directly to WebView windows and
  feed the native RTSS OSD publisher; Electron is not the RTSS consumer in
  normal Tauri runs. VRAM temperature is resolved as IGCL
  `vramCurrentTemperature` first, then the LHM memory-junction sensor for the
  matched adapter, and only then null. The resolved sample carries
  `vramTempSource: "igcl" | "lhm" | null`, and the source is sticky per lane;
  a null/unsupported item is logged with the structure size/version and raw
  value instead of disappearing. `gpu_telemetry` shipped in the 1.4.0 package
  as an orphaned module with no callers, so the native lane never issued the
  IGCL query and VRAM temperature stayed absent there; the fixes wire it in.
  Windows D3DKMT node utilization and the PDH GPU Engine fallback are native. Native NVML/ADL sampling covers the
  no-device/fallback lane and `vendor-info:get` covers OS rows; native
  OS-only GPU inventory is merged from SetupAPI/registry.
  NVML/ADL select the provider instance by the target BDF, so secondary
  non-Intel overlay lanes resolve OS-only ids too.
- Native non-Intel telemetry (`vendor_telemetry.rs`, `adapter_luid.rs`,
  `gpu_memory.rs`, `cpu_frequency.rs`, `cpu_power_info.rs`) is
  **unit-proven and hardware-unverified**. The Intel dev host has no AMD or
  NVIDIA driver: the OD5 ABI, the DXGI `(VendorId, DeviceId, SubSysId)` LUID
  match, the D3DKMT resident-VRAM sum and the CPU source chain are pinned by
  unit tests and fixtures, not a live non-Intel GPU. Verified live on the B580:
  D3DKMT node utilization, PDH GPU Engine, D3DKMT segment bytes and the CPU
  lane. Unverified live: ADL clocks/temperature/fan, NVML reads, AMD `powerW`
  (LHM-sourced) and NVML `memory.used` comparability with WDDM dedicated
  usage. See `docs/non-intel-gpu-telemetry.md` and its manual verification.
- Native sysinfo derives ReBAR from the OS-assigned BAR (`native_sysinfo.rs`,
  ConfigMgr `ALLOC_LOG_CONF`, unelevated), with WMI and the D3D12 full-VRAM
  probe as additional evidence and IGCL `resizable_bar_enabled` as
  corroboration only. The three-state truth table is: an assigned BAR of at
  least 2 GiB is `on`; a successful ConfigMgr small range is `off`; a plausible
  (at least 256 MiB) WMI range is `off` only with explicit
  supported-but-disabled driver evidence; WMI below 256 MiB is no observation;
  unreadable or conflicting stays `unknown` (never `off`). Rows carry
  `rebarActive`, `rebarSource` (`configmgr`/`wmi`/`d3d12`/`igcl`/null),
  `rebarBarBytes` and the raw driver answer, and each adapter appends one line
  to `%APPDATA%\\ArcPower\\rebar-diagnostic.log` under one session header
  (256 KiB rotation). The Electron `sysinfo.js` differential mirrors the same
  precedence. Live evidence is the owner's B580 (ConfigMgr 16 GiB versus WMI
  20 MiB); A-series and OEM-driver behaviour is unverified.
- Native sysinfo also reads the NEGOTIATED PCIe link per display devnode
  (unelevated, read-only ConfigMgr devnode properties: `CM_Get_DevNode_PropertyW`
  plus a bounded `CM_Get_Parent` walk of at most 8 same-device ancestors):
  `DEVPKEY_PciDevice_CurrentLinkSpeed/CurrentLinkWidth/MaxLinkSpeed/MaxLinkWidth`
  from the SDK's `pciprop.h` seed GUID, exact `DEVPROP_TYPE_UINT32` 4-byte
  values only, joined to `videoControllers` by unique normalized PNP identity.
  Current and maximum are separate fields; an uncorroborated Gen1 x1 endpoint
  yields to a wider ancestor, which is labelled `parent` because an ancestor
  link is not necessarily the GPU-to-slot link. A maximum alone is never
  shown as current, and a node with no PCI surface ends the walk (loops and
  the depth cap are reported as neutral categories).
  The Dashboard inline display prefers the validated OS system-info snapshot
  and shows only the detected current PCIe generation and width inline beside
  the GPU name (`@ PCIe 4.0 x8` for Gen1-5 and `@ PCIe 6.0 x{width}` for
  Gen6) with the CPU-frequency accent styling. When the OS snapshot has no
  validated link, it falls back to the one-shot Intel-driver reply's current
  `{gen,width}` link (`@ PCIe 3.0 x8`). The OS-snapshot tooltip shows only the current
  link, source attribution for an ancestor link, and the idle-downtrain caveat:
  `Current: PCIe 4.0 x8. Last system-info snapshot; the link may downtrain at
  idle and is not polled live.` An ancestor adds ` reported by {source}
  (ancestor link may differ from the GPU endpoint)` before the final period.
  A driver-sourced tooltip states the source and link status honestly (for
  example `Intel driver reports PCIe 3.0 x8 (link status: unknown). One-shot
  snapshot; not polled live.`). A `link-error` reply never produces an inline
  or tooltip link. When neither source has a link or the reply has no current
  link, the row falls back to `@ PCIe -` with a neutral reason. Nothing polls
  or refreshes either value periodically. No ReBAR or
  threshold verdict is derived from it. Fake-tested only; no live-device acceptance.
  The selected payload is canonical nested `pcie.reason` (never a sibling
  top-level `pcieReason`); the renderer reads the canonical shape first and
  tolerates the deprecated top-level form only for version skew. The shared
  `src-tauri/src/backend/fixtures/pcie-controller-shapes.json` fixture pins
  both sides through real-shape tests; the old renderer check UI model and
  its `pcie-check-replies.json` fixture are removed.
- The declared `pcie:check-link` bridge channel and its native backend are
  used once automatically per app session: on the first Dashboard render
  with an eligible discrete Intel GPU row (Intel 0x8086, non-integrated,
  deviceKey, normalized PNP id, nonzero BDF), the renderer invokes the
  existing channel exactly once behind a module-level session flag. There is
  no button and no `.pcie-check-*` chrome; remounts, re-renders and
  navigation never re-call it and nothing polls. The read is one-shot,
  read-only and unadmitted with the fixed 3 s bound (189 invokes / 23 events;
  the two profile-transfer file channels and the Intel driver active-download
  snapshot are the additional invokes). The
  backend stays read-only and unadmitted as
  documented in `docs/tuning-safety-model.md`; no hardware probe or live call
  is made by this task.
- The tray right-click surface is a host-owned borderless WebView
  (`tray-menu` role) with the Active Profile chevron flyout, roving-tabindex
  keyboard model, `role=menu`/`menuitem`/`menuitemcheckbox` semantics (several
  profiles can be active at once, one per GPU) and a forced-colors/
  prefers-contrast pass. It reuses the native menu ids
  (`toggle`, `apply-profile:<id>`, `record`, `replay`, `overlay`, `quit`)
  and therefore the existing `tray-action` dispatch and tray rebuild. The
  window is created lazily after the first right-click and kept hidden; until
  that hidden renderer is ready the native Win32 `HMENU` is shown. Mock
  sessions create no tray at all (`tray::create` is skipped), so neither menu
  exists in mock and the custom menu can only be exercised on a live desktop.
  The popup window is one transparent rectangle, so the host clips its hit
  region (`SetWindowRgn`) to the menu and flyout panels plus the gap between
  them: the blank area beside the shorter flyout stays click-through instead of
  swallowing clicks meant for the window underneath. Host timings are logged to
  `%APPDATA%\ArcPower\webview.log` as `[tray-menu] renderer ready in N ms`
  and `[tray-menu] warm open in N ms`. The renderer pipeline was measured in
  an Electron harness (document load ~100-125 ms, first open pipeline
  ~20-50 ms, warm open ~20-35 ms); end-to-end WebView2 window creation and
  focus return are not yet measured interactively.
- The native host owns the tray (show/hide, quit, apply-profile relay, rebuild,
  recording badge), suspend/resume notifications, the
  overlay/advanced-overlay/postprocess global shortcuts, and the recording
  toggle/save/screenshot hotkeys. Fan-resume restore also runs natively after
  suspend/resume. The apply-profile action is relayed to Electron; installation
  and removal are owned by the standard NSIS setup (`build/setup.nsi`), and the
  installed updater remains host-side. The setup is per machine
  (`$PROGRAMFILES64\Arc Power`, HKLM registration, its own `uninstall.exe`,
  Start Menu shortcut, opt-in Desktop shortcut) and keeps user data unless the
  explicit cleanup is chosen; the updater exits, stages a supervisor and runs
  `Arc-Power_Installer.exe /S /D=<install dir>` with `/D=` last. The Rust
  `--install`/`--uninstall` executor, WebView setup window and uninstall-worker
  scaffold are removed. One interactive install/uninstall cycle ran on the
  dev machine on 2026-12-07 against a pre-final artifact (captures in
  `dist/installer-live/`, not in git) and exposed the `$APPDATA` cleanup defects; the
  current `build/setup.nsi` still needs the elevated VM pass
  ([manual checklist](../manual-verification/installer.md)) before shipping; a
  scrubbed copy of those captures is committed in
  [install-cycle evidence](../manual-verification/evidence/2026-12-07-install-cycle/README.md)
  and is diagnostic, not the gate.
- Native device selection (`device_selection.rs`) owns
  `device-selection-request`, `device-selection-generation-get`,
  `device-selection-push`, `device-preferred-get` and `device-set` in normal
  Tauri runs, including role-targeted request/updated events, generation
  ownership, lossless wire relay and QueryDisplayConfig active-display proof.
- Native Advanced Overlay (`advanced_overlay.rs`) owns
  `advanced-overlay:get-state/toggle/close` and the panel settings event in
  normal Tauri runs and the isolated `--mock` host, including native window
  creation/lifecycle, DIP geometry, hotkey-registration truth, broker-forward
  routing and post-settings-save refresh. Mock uses an inert hotkey callback
  (`hotkeyRegistered: false`), starts with the master switch off (mock
  `profiles-settings-save` fails closed), requires the isolated
  `ARC_POWER_TAURI_MOCK_ROOT` with `APPDATA` and the settings store under that
  root for panel creation, and destroys a live panel on shutdown. The panel's
  other tuning/graphics/recording/OBS channels are not owned by the hub; in
  mock they follow the normal channel matrix (native mock or fail closed).
- Native screen post-processing (`postprocess_sharpening.rs`) owns the
  Sharpening/ASR channels, settings file, foreground identity, the separate
  `ArcPower.ScreenSharpen.exe` helper's lifecycle/protocol, status/global
  events and the native `postprocess-scale` shortcut in normal Tauri runs.
  Production native Tauri opens both screen effects for all users
  (`allow_capture_overlay: true`, `allow_asr_capture: true`), so stored
  preferences are preserved and new enables are accepted; the helper launches
  only after an explicit Scale selection enables an effect. Every new helper
  spawn first checks the single RTSS profile writer's
  `ArcPower.ScreenSharpen.exe` compatibility profile (`FramerateLimit=0`) and
  is blocked with an actionable status reason when RTSS conflicts; helper
  reuse does not respawn. That check enumerates `Profiles\*.cfg` on disk
  rather than calling RTSS `EnumProfiles` in-process (see the RTSS bullet
  below). The non-mock Electron entry also constructs the
  runtime with both flags true. The earlier 2026-11-26 gate flip is superseded;
  the 2026-12-29 FG-off live baseline measured the overlay's
  composition/frame-pacing path (PresentMon `Composed: Flip` for both game and
  helper; helper display-change coverage 68.5% vs game 99.8%), and live A/B with
  the new AIS pacing helper is pending. The flip-discard presenter is
  diagnostic-only; the default remains the shipped legacy composition presenter,
  and the headless evidence is in
  `docs/sharpening-presenter-flip-2026-12-08.md`; the committed helper was
  rebuilt for the 2026-12-29 AIS pacing fix and its `HELPER_SHA256` pin updated.
  It was rebuilt again for the 2026-12-29 Tranche 1 helper CPU/latency
  refinements (deadline message wait, cursor ask-target cache with one pointer
  read, 1 s output-eligibility recheck with display/DPI message invalidation,
  notified cursor asker, non-move dispatcher prune, survivor-only bounded WGC
  drain; review fixes: `IDXGIFactory1` recreated when `!IsCurrent()` and reset
  with the host, WGC raw frames closed before `Recreate` on size change);
  defaults, routes, presenter, overlay styles, DWM registration and shaders are
  unchanged. Route split (2026-12-29): ASR-only (`ASR <pid> <creation>`, AIS off) uses the
  DWM thumbnail host `ArcPowerThumbnailAsrHostV1`; ASR+AIS (or sharpness > 0)
  uses `SCALE <pid> <creation> 1 <pct>` and the WGC overlay
  `ArcPowerScreenSharpenOverlayV1`. The committed helper was rebuilt for the
  2026-12-29 ASR-only cursor/input correction, the 2026-12-30 combined ASR+AIS
  cursor/input parity fix, the 2026-12-30 combined click-delivery/dispatcher
  timeout policy fix, and the 2026-12-30 Track B P1 flag-gated tick-cadence
  presenter experiment plus its tick-loop ordering fix, the r4 tick-loop
  instrumentation / phase-timed min-ticks hardening, and the r5 GPU-submitted
  ordering completion amendment (source/probe verified; `HELPER_SHA256` =
  `4681BEF79569BFACEE01FD28F23B3DA19E8375DB54704B6B63C6C650FD2CB1F8`, 904,704 B;
  probe build `4DB1EA18...` passed 17 of 18 headless probes including
  `--probe-tick-plan` (submitted render presentable while the diagnostic query
  is pending, 14 ms query-latency stateful models, spacing grant/hold/no-bypass,
  occlusion skip/recovery), while `--probe-combined-cursor` exits 1 in this
  desktop session with the same `spriteSeen=0 drawFail=1` failure on the r4
  helper `F6E8EE96...`; `--probe-dwm-fill` was not run;
  `--present-cadence=tick` + `--present-min-ticks=<1|2>` remain opt-in,
  default stays `source`, Windows 11 build 22000+ with dynamic dcomp clock and
  source fallback; `INFO TICK_STATS` (under `ARC_POWER_CAPTURE_STATS=1` in
  tick mode only) reports observed tick rate, hold/skip reasons, present gaps,
  query-ready age (`presentQueryReady`/`presentQueryPending`/
  `presentQueryAgeMean`/`presentQueryAgeMax`) and outside-wait work; r4
  measured the completed-query gate at 66.36/s (`flushToReadyMean=14.066 ms`,
  `holdRenderIncomplete=3251`); the r5 completion amendment (GPU-submitted
  ordering: render+flush presentable without CPU-waiting on the event query;
  DXGI flip/DComp ordering completes submitted GPU work before display; the
  waitable token still gates backbuffer reuse; thresholds unchanged) passed the
  overlay-only calibration against running E33 PID 10336: 87.69/s (2631
  presents/30 s) and repeat 88.06/s (2642 presents/30 s), `holdRenderIncomplete=0`,
  `duplicatePresents=0`, `subMinTickPresents=0`, `renders≈presents`, ring
  counters clean, `presentQueryPending=1717/1762` (`presentQueryAgeMean≈10.0 ms`),
  no fallback, config unchanged; the full live A/B matrix remains NOT RUN
  (separate live gate) and `tick` stays diagnostic-only per
  `docs/sharpening-present-clock-2026-12-30.md`; stateful models cover the
  planner/order predicates only, while dynamic clock/wait/occlusion/GPU-query/
  live tick wiring remains live-gate-only);
  The committed helper was rebuilt again for the 2026-12-30 r6 load-diagnosis
  helper GPU scheduling priority diagnostic: `--gpu-priority=<spec>` /
  `ARC_POWER_GPU_PRIORITY` (default/empty `off`, CLI > env > default)
  applies `IDXGIDevice::SetGPUThreadPriority` right after device creation
  (`rel:<n>` -7..7; `abs:<n>` 16..29 encoded `0x40000000 | n`, bit 30
  absolute-priority flag / `D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE`,
  Windows 10+, with 30 = hard realtime and 31 = internal use, both rejected)
  and optional `proc:high|proc:realtime` `SetPriorityClass` (raises the
  helper process CPU scheduling class; no explicit `SetThreadPriority`);
  invalid input warns and uses `off`, an exact empty `--gpu-priority=` is
  present as off/source=cli and overrides the environment, API failure warns
  once and leaves the affected priority unchanged (a QueryInterface failure
  leaves GPU priority unchanged while process tokens may still apply), and
  every device init logs `INFO GPU_PRIORITY requested=... applied=... hr=...
  gpuThreadPriority=... processPriorityClass=... source=... processHr=...`
  including `requested=off`. Capture/render/present/swapchain code is
  unchanged; `off` scheduling is unchanged and the always-logged
  `INFO GPU_PRIORITY` line is the only new output. r7 review fix: the exact
  empty `--gpu-priority=` argv form is recognized as present and resolves to
  off/source=cli, overriding a non-empty environment, with argv-path probe
  coverage. `HELPER_SHA256` =
  `478122DAB60A16609B897CA59021A1A5EEF03128D18FBE244E4E0304B95EEB14`
  (935,424 B; source `B2CAE480...`), new CPU-only `--probe-gpu-priority`
  passed with the other run probes (18 probe modes incl.
  `empty-cli-argv=off-over-env`; `--probe-combined-cursor` exits 1 with the
  pre-existing sprite-draw/`spriteSeen=0` environmental failure;
  `--probe-dwm-fill` not run). No live sweep or promotion was run: `off` remains the default and
  the flag is diagnostic-only per
  `docs/sharpening-gpu-priority-2026-12-30.md`;
  The committed helper was rebuilt again for the 2026-12-30 research-deferred
  `--direct-sample=<0|1>` / `ARC_POWER_DIRECT_SAMPLE` (default off, CLI > env >
  default, bare `--direct-sample` = 1; invalid warns and uses off) diagnostic
  optimization: on the WGC AIS-only DirectRcasPs path it binds the WGC capture
  texture directly as the RCAS SRV with the client crop origin/size
  (`outputViewportOrigin.xy` origin, `.zw` size; new `RcasDirectPS` entry in
  `fsr1/ArcPower.Fsr1.hlsl`; out-of-crop taps return zero to match the
  pre-cropped copy path) and skips the WGC-to-`cropTexture`
  `CopySubresourceRegion`. The WGC frame stays in the existing 2-slot release
  ring as a staged direct slot until an event query ended after the RCAS draw
  completes (flushed before Present); compute EASU/RCAS upscale, SET/DDA, ASR
  and combined cursor routes are unchanged; SRV/crop/geometry failures warn
  once and fall back to the copy path; flag-off output/render path is
  unchanged and `directSample=1` (plus `directSampleRenders`/
  `directSampleFallbacks` on CAPTURE_SUMMARY) is reported only when enabled.
  `HELPER_SHA256` =
  `59EC376DE4471D920CB50C1886DC835ED58C9B7736FA451788B25E2F374CC75D`
  (973,312 B; source `CDC3A2E6...`, FSR shader `7A8B85A2...`; headers
  unchanged ThumbnailAsr `61E39372...`, CursorTransform `66DBE34D...`,
  WindowCapture `A5C9D4A0...`). New headless WARP `--probe-direct-sample`
  passed with the other run probes (19 of 20 exit 0; `--probe-combined-cursor`
  exits 1 with the pre-existing sprite-draw/`spriteSeen=0` environmental
  failure; `--probe-dwm-fill` not run); `--probe-fsr-shader` entries updated
  for `RcasDirectPS`; `--probe-fsr-compute`/`--probe-wgc-release` pass. No
  live game/helper/PresentMon sweep or promotion was run: `off` remains the
  default and the flag is diagnostic-only per
  `docs/sharpening-direct-sample-2026-12-30.md` (pre-registered live cells
  and gates for `off`/`direct`/`abs:24`/`abs:24+direct` in FG ON/OFF);
  The committed helper was rebuilt again for the 2026-12-30 render-scoped GPU
  priority diagnostic `--gpu-priority-scope=<all|render>` /
  `ARC_POWER_GPU_PRIORITY_SCOPE` (default `all`, CLI > env > default, invalid
  warns and uses `all`): `all` preserves the init-once GPU priority; `render`
  defers only the `rel`/`abs` GPU token to the shared `renderPreparedFrame`
  path (WGC source/display/tick and SCALE; process tokens stay init-once;
  legacy SET `render()`/`renderASR()` stay baseline) - boost before the first
  render command, end+flush a completion event query and wait at most 50 ms
  while boosted, restore init baseline priority before Present/next capture;
  timeout/failure/exception restores and proceeds (never fatal), warning once
  and counting boosts/restores/failures/timeouts in `INFO CAPTURE_SUMMARY` only
  when `scope=render` with a non-off spec. `INFO GPU_PRIORITY` now always
  appends `scope=<all|render>` (off scheduling and prior fields unchanged;
  render-scope init reports only init components, GPU-only cell
  `applied=none` deferred). `--probe-gpu-priority` extended for scope
  parsing/precedence/argv/env/invalid fallback, init plan, fallback decision
  and pure boost-render-wait-restore-present ordering. `HELPER_SHA256` =
  `62ACAB4B3889D2CC4AE0D658802968295EC03FCAC53019DC0AF5E08DB781A0AC`
  (992,768 B; source
  `DD6AA3E7C26AC7E5351665915CE44574051E4B5A90984EFFD54DFD3E5DB278E0`, FSR
  shader/headers unchanged); probe build `4E9B78D7...` (992,768 B) passed 19
  of 20 run probes (`--probe-combined-cursor` exits 1 with the pre-existing
  environmental sprite-draw/`spriteSeen=0` failure; `--probe-dwm-fill` not
  run); release host rebuilt (6CC577C5F00A37C45CE73A3A70F4918AE1AFA05AFC66F3E36067069A79154486, 40,267,264 B). No live game/helper/
  PresentMon/E33 run, Sysman/IGCL, packaging or promotion was performed:
  priority default remains `off` and scope default `all` per
  `docs/sharpening-gpu-priority-2026-12-30.md`;
  packaged 1.4.x helpers predate the 10 Dec and 29-30 Dec fixes. The P0 live
  baseline on the packaged `470FE104` helper established that E33 answers
  `WM_SETCURSOR` FALSE in both menu and gameplay and that game-thread capture
  or ClipCursor distinguishes gameplay (hidden) from menu; the three-mode
  cursor policy (Sprite/Hidden/visible fallback, arm snapshot, explicit
  `IDC_ARROW` 0x10003) and probes are headless evidence only. Route policy
  wording: AIS-only (`SCALE <pid> <creation> 0 <pct>`) stays click-through
  (`WS_EX_TRANSPARENT`, no cursor transform); combined ASR+AIS
  (`SCALE <pid> <creation> 1 <pct>`, WGC overlay) is interactive (no
  `WS_EX_TRANSPARENT`) and now owns the same ASR three-mode cursor policy,
  off-thread `ThumbnailCursorAsker`, 50 ms scheduled hidden-poll cadence
  (wall interval also includes the loop wait) with 2-poll hysteresis, arm
  snapshot before overlay creation, per-tick draw/blank
  re-assert (never `SetCursor(nullptr)`), draw-failure visible fallback with
  routing kept, `RestoreMode::Asr`, release on stop/Alt-Tab/foreground-loss/hide,
  the `asrHostRegion` union hit region with visible-band bar/cropped rejection,
  and a baseline that absorbs the asker's synthetic null-target publication so
  initial/startup authority remains VisibleFallback until a real target answer
  (timeouts before the first answer retain VisibleFallback). Combined click
  delivery now reuses the unchanged `ThumbnailGesture` through a geometry-gated
  wrapper: ASR-style pre-reconcile, latched stationary press point, drag release
  point, original-recipient retention, once-per-tick physical-key reconcile,
  per-held-gesture up on capture loss with geometry retained until teardown, and
  200 ms single-attempt button sends whose timed-out down is treated as possibly
  delivered/held and enters sticky posted ordering (matching up never
  suppressed); bounded `INFO MOUSE_FORWARD` stats print alongside
  `CAPTURE_SUMMARY` only when non-zero. Mapping is unchanged; warped mode uses
  the real OS pointer, so injected `mouse_event` is not a valid live gate.
  Live E33 acceptance for the rebuilt helper (menus, gameplay
  hidden, combined route, Alt-Tab/STOP, perf/PresentMon) and the AIS live gates
  remain open; no live pass is claimed.
  WGC capture also clears the Windows 11 yellow capture border
  (`IGraphicsCaptureSession3.IsBorderRequired` after the once-per-process
  `GraphicsCaptureAccess.RequestAccessAsync(Borderless)` request, logging
  `INFO CAPTURE_BORDER`); Windows 10 lacks that interface and keeps its border,
  and Windows 11 keeps it when Settings > Privacy & security > Screenshot borders
  is disabled. The property readback is not visual proof, so a live border check
  is still pending.
- Native Graphics (`graphics.rs`, `shared_memory_override.rs`) owns
  `graphics:get`/`graphics:apply` and the `graphics:state-updated` push (main +
  advanced-overlay) for elevated, non-mock Tauri runs: IGCL 3D features 1/2/7/9/
  15-18, the fixed HKLM DxgKrnl shared-memory override, and an RTSS-first global
  FPS limit with driver fallback, read-back verification and cleanup-pending
  handling. A narrowed Arc Sleep gate delegates before any read/write only for a
  journal record this build cannot parse (a foreign owner); Arc Sleep journals,
  pending base changes and enabled Base Caps are handled natively, and Base Cap
  writes go through the controller transaction. The legacy IGCL 3D feature-7
  sharpening setter (`set_sharpening`) is in-process with no child helper, so
  driver faults there are not isolated. It is not the screen overlay, which is
  the separate `ArcPower.ScreenSharpen.exe` helper above; the Graphics page
  strips the driver setter from its editable draft (`delete draft.sharpening`
  in `pages/graphics.ts`), so persisted values stay readable but are not
  applied from that page. Fake-seam tested; the live Graphics-tab pass and a
  real RTSS limiter apply/restore remain desktop gates.
- B390 / Panther Lake (fix landed, hardware verification pending - Task 0 B390
  diagnostics; B390 is not claimed supported): the native IGCL locate now
  prefers the exact active integrated-GPU package (and the iigd_dch DriverStore
  family Panther Lake iGPUs install), so graphics reads can locate the active
  IGCL package instead of vanishing; locate/enumerate failures are logged once
  per process to the graphics diagnostic. All Panther Lake tuning writes are
  held by design (laptop iGPU, PCI 8086:B080/B081/B082/B084/B090 guard gating
  every apply core and the services.rs routes, including waiver-accept,
  reset-to-defaults, the fan-resume waiver and the fan probe) - driver-reported
  readings stay read-only. Recorder fixes landed in the native engine and the
  Electron pure twins: adapter LUID is threaded/resolved from the selected GPU
  (incl. the Rust array-LUID [low, high] parity shape) before START, start
  retries are bounded to retryable engine rejections, and unresolved-LUID /
  encoder errors surface instead of failing silently.
- Native Display (`display.rs`, `display_apply.rs`, `display_wire_format_apply.rs`,
  `display_scaling_apply.rs`, `display_scaling_state.rs`,
  `display_retro_scaling_apply.rs`, `display_color_state.rs`,
  `display_color_apply.rs`, `display_color_capabilities.rs`,
  `display_color_projection.rs`, `display_global_vrr_apply.rs`,
  `display_global_vrr_registry.rs`, `display_arc_sync_apply.rs`, `display_lock.rs`,
  `display_igcl_dll.rs`, `windows_display_modes.rs`) owns `display:get`
  for complete preflight-accepted candidates and the composed `display:apply`
  order for elevated, non-mock Tauri runs: quantization, wire format,
  `scalingMode` (identity/centered/stretched/aspect-ratio-centered-max, method
  mirror and coupled Retro exit), standalone Retro Scaling, display colour plus
  the `replaceExistingColorSettings` flag, Custom scaling, boolean
  `variableRefreshRate` and `globalVrrMode`, under one `DisplayLockGuard` with
  staged and final reads. `display:get` reconciliation is tri-state: a pre-write
  decline writes nothing and delegates to the broker, a commit-loop failure
  fails closed. All of this is fake-IGCL/seam tested and **no Display
  transaction is live-verified**; Custom and display colour are the least proven.
  Still broker-owned: entering Retro Scaling (the UI's two-control
  `scalingMode:'identity'` + `scalingMethod.enabled:true` pair is declined by the
  Scaling Mode shape gate, which accepts `scalingMethod` only as a disable
  companion, so the plan never reaches the standalone Retro step), mock and
  unelevated runs, dynamic preflight declines, and shape-gate declines
  (pair without `scalingMode:'custom'`, custom mode without its pair,
  `hardwareModeSet:false`, flag-only colour, unknown keys). A standalone
  `scalingMethod` request is one control and IS native, enabling or disabling -
  only the entry pair declines. A standalone *enabling* `scalingMethod` combined
  with another control is a different refusal, made by the plan's
  `enabled && !single_control` check at the standalone Retro step; the UI does
  not produce that shape. Deliberate divergence: a Custom rollback requires a
  present witness equalling the tuple this transaction wrote plus a matching
  fresh GET, so a foreign or unwitnessed read-back is never rolled back where
  Electron would roll back; the accepted residual is an external writer landing
  on the exact neutral tuple (ABA). External writers (Windows, IGS, driver apps)
  are still not excluded atomically.
- Native Arc Sleep (`arc_sleep_system.rs` over the controller/policy/limiter
  modules) owns the policy loop in elevated, non-mock Tauri runs: monotonic
  clock, `GetLastInputInfo` idle time, selected-device telemetry `gpuUtilPct`
  (timestamped samples older than 5 s are rejected rather than treated as
  current load), the shared native FPS provider (RTSS foreground rows -> bundled
  `PresentMon64.exe` sidecar -> null), RTSS via the single
  `RtssProfileController`, and the IGCL feature-2 fallback. The controller is
  constructed once, ticks from the host event loop, stops on suspend/shutdown
  and restarts on resume, and adopts a saved `arcSleep` policy from the store's
  cached settings snapshot; its normalizer uses the shared policy bounds and
  defaults.
- Arc Sleep route/ownership truth: the limiter route is bound to the selected
  `(deviceId, deviceKey)` identity and provider/routing caches invalidate on a
  selection change; a changed selection restores and clears a settled IGCL
  route before resolving the new device, while protected or pending journals
  retain their original route. A throttled (5 s) availability probe migrates an
  IGCL-owned cap to RTSS only after restoring the IGCL baseline and verifying
  the RTSS read; RTSS loss with an active RTSS journal reports
  `recovery-pending` with the journal protected, while base-only RTSS ownership
  falls back to IGCL. A base-only cap has no transient journal, so switching
  the selected GPU or migrating IGCL->RTSS while base-only resets the route and
  re-applies the base cap without restoring the old adapter's cap; a settled
  transient journal fully restores the old device. Foreground FPS has no selected-GPU per-process proof in
  this host: it is reported in diagnostics as `gpu-unconfirmed` and never
  seeds or repositions the adaptive cap (sustained-load fallback steps still
  apply).
- Arc Sleep snapshot/recovery truth: additive fields are `limiterRoute`,
  `idleEnabled`, `adaptiveEnabled`, `baseCapEnabled`, `limiterPaused`,
  `journalProtected` and `protectedLimiter`; a paused/protected journal reports
  its original provider and device even after a failed provider read. An
  `external-change` latch is cleared only by an explicit same-base Base Cap
  Apply/Resume on the verified original provider, never by automatic polling.
  A disable transition restores the baseline and clears ownership; disabled
  ticks stay read-free, while an explicit page-open/Base Cap inspection forces
  one cheap RTSS probe (`refresh_for_inspection`). An unreadable (invalid)
  journal is recoverable through an explicit policy save or Base Cap Apply; an
  elevation refusal is actionable and retried by an explicit Apply.
  `arc-sleep-state-get` and `arc-sleep-base-cap-get` are native in elevated,
  non-mock runs. Mock runs return a native disabled-shape snapshot (full
  additive fields, `status: "disabled"`) and a coherent mock Base Cap read;
  unelevated non-mock runs return the explicit `elevation-required` snapshot
  and elevation error message instead of a failed-closed channel. There is no
  Electron controller fallback. A live limiter apply/restore remains an
  approval gate.
- Native Stability runs (`stability_runtime.rs`, `stability_workload.rs`,
  `stability_whea.rs`) own `stability-run-start/status/cancel` and the
  main-only `stability:status` event: native D3D11 workload, WHEA polling,
  telemetry/RTSS sampling, durable-key revalidation, reports and cleanup.
  `stability-run-status` is total for a run id: the active run answers with its
  live status, the run that just finished stays answerable by its id with the
  terminal status (state `completed`/`aborted` plus outcome/reason) after it
  leaves the active slot, and an untracked id answers an explicit
  `state: "unknown"`, `known: false` record instead of null. Only "no run id
  and no active run" is null. The Electron lifecycle service carries the same
  contract for the mock/unelevated path.
  Live GPU stress remains an explicit approval gate; reports list/latest were
  already native. TDR detection is native and additive: `tdr_policy.rs` reads
  `TdrLevel` / `TdrDelay` / `TdrDdiDelay` at launch, records the boot epoch in
  `%APPDATA%\ArcPower\tdr-policy.json` and publishes `tdrPolicy`
  (`state`, `code`, `rebootPending`, `effective`, `observed`, `reasons`,
  `detail`) on `registry-catalog` and on run start/status/report, with a
  warning note in the Stability dialog; the renderer's Auto Tuning start gate
  reads the catalog verdict and blocks an unsafe, reboot-pending or unknown
  policy in both entries (Overclock and Undervolt). Revert (the existing
  consented `tdr-delay` action) is offered for any initially unsafe or
  reboot-pending verdict - the host does not say which source wrote the
  registry values - while an unknown verdict shows Proceed anyway / Cancel
  alone. The restart note appears for a pending change and after a revert
  whenever the fresh verdict is still unsafe or the catalog could not be
  re-read. The runtime watchdog aborts a wedged
  submitter as `workload-stalled` after 3 consecutive non-advancing checks
  (2 below a 400 ms cadence; cadence 250-2000 ms, default 600 ms), the workload
  hang deadline is 5000 ms, a device-loss/TDR signal outranks the generic
  `unavailable` outcome, and the telemetry lane's live `driverError` flag
  feeds `driverErrorCount`. These are additive read-only reply fields: no
  bridge method, request payload, or existing reply field changed - the new
  `tdrPolicy` object is added to the existing `registry-catalog` reply and to
  run start/status/report. Fake/fixture tested; no live TDR-policy or watchdog
  pass has been performed.
  **Host failure taxonomy (additive):** a finished status and its saved report
  may also carry `verdictClass` (`pass|benign|inconclusive|setting|fatal`),
  `verdictReasons` (`[{code,class}]` from a fixed host-independent
  vocabulary) and `segmentSummary` (the first non-pass segment). Precedence is
  fatal > setting > inconclusive > benign > pass, and the class is the maximum
  of the run's findings. The renderer treats benign as a noted pass, setting as
  a step-down, inconclusive as a ladder stop (row unverified, pre-sweep tuple
  restored, no retry) and fatal as abort/restore; a legacy host that publishes
  none of the fields keeps the old behavior. The native `outcome`, the revert
  decision and the combined-session `validation` flag are unchanged.
  Verification limits: fake/fixture only - native contract/runtime unit
  fixtures and fake-bridge renderer tests; no live GPU, driver, WebView2 or
  Event Log proof.
  **Renderer abort/revert surfaces (contract B1, B4):** `stability-run-start`
  accepts additive `onAbort` ('none'|'restore-lkg'|'reset-default') and
  `validation` fields, and status/report may carry `revertState`,
  `reverted`, `revertTarget` and `revertError`. The renderer treats every
  revert field as optional: an older host that ignores the request leaves the
  surfaces claiming nothing. `pure/stability-outcome.ts` owns the abort
  vocabulary and `revertSuffix`, so a monitoring abort always names the revert
  (pending / reverted to stock / reverted to last verified / FAILED) instead of
  a bare "Aborted". The manual-apply supervised window **shipped in B4b** on B2's
  native durable lease and is now an **opt-in Stress Test**: the Apply card
  carries a "Run stress test after apply" box (default OFF, session-only,
  rendered only while a change is pending; the GPU-lock editor row carries the
  same box and both share one flag). With it ON, an apply that lands a control
  starts ONE 60 s `stability-run-start` validation stress test - the same
  window and cadence Auto Tuning's final validation uses (a shorter window let
  a marginal VRAM tuning pass by luck) -
  (`onAbort:'restore-lkg'`, `validation:true`, `probeInterval:1`) and shows a
  cancellable countdown banner ("Keeping this tuning if the next N s stay clean — Revert
  now" / "Revert now" / "Cancel"). The countdown counts down the host's own
  `effectiveDurationSec` (from the start reply and every status), never the
  renderer's requested constant, so a host clamp or lengthening is never
  contradicted; mid-window the remaining seconds name their window ("… next
  10 s stay clean (of the 60 s test) …"), and a start reply the host already
  settled (refused workload, an immediate `not-stressing` abort) settles the
  window instead of painting a fresh clean-window promise. A host `passed`
  verdict is kept only when the window also measured enough coverage and load:
  at least 150 artifact checks (or 4 checks/s) AND at least 50 GB/s of unique
  DRAM traffic. A weak or unmeasured window is applied-but-unvalidated
  (`unsoaked`, reset offered), never silently kept; the banner names the
  measured `N checks, X/s` evidence. This closes the lucky-pass path that
  could poison `tuning-lkg.json`, and the `restore-lkg` lease still reverts
  the tuple on the native non-pass. A failed run names
  the host's own reason: a known `abortReason` through
  `stabilityAbortReasonCopy` (now including `not-stressing`), otherwise the
  host's quoted `workloadReason`/`workloadError`, never a bare "error". With
  it OFF the apply is apply-only: no run,
  no window, no validation claim. The same boolean rides the apply payload as
  an additive `stressTest` field (`{expectedTarget, stressTest}`), so the
  native owner writes the durable manual-apply lease ONLY for a stress-tested
  apply and an apply-only write leaves no lease behind (no boot restore, no
  Auto Tuning block). A stock-equalling write never starts the test even when
  opted in: a reset to default, a payload whose tuning controls all equal
  their `caps.ranges[key].default` (the same comparison behind
  `tuningStateIsStock` / Reset to default), or a GPU lock that resolves to the
  clamped { 0 V, 0 MHz } offset reset. Dismissing the countdown leaves the run
  guarding the tuning, and dismissing a settled verdict hides that banner for
  good.
  `pure/tuning-supervise.ts` is a display-only state machine
  (`soaking → kept | reverted | revert-failed | unsoaked`); its `validated`
  flag is true ONLY on the host's authoritative `passed` verdict (never a
  `warning`, a legacy `completed`, or a missing outcome). The host now
  transports that verdict: the terminal status publishes the classified
  `outcome` (`passed|warning|no-workload|unavailable|aborted|cancelled`)
  while `state` keeps the raw lifecycle value (`completed|aborted`), so the
  push event, the retained terminal status and the saved report always agree.
  Before this fix the status carried the raw `completed` and every supervised
  pass read as "not passed / no revert". A revert renders
  `revertSuffix`, and a failed revert (or a non-pass with no revert evidence)
  toasts an error and offers Reset to defaults bound to the ORIGINATING device,
  announced only after `resetToDefaults` returns a stock `ResetResponse.state`.
  A refused start (unsafe TDR policy, an active run) degrades to "Tuning kept
  without a stress test" with `validated:false`. A settle that PUT THE TUNING
  BACK (`reverted`: the host's LKG/stock revert, its stock fallback, the
  once-per-generation auto-reset and the verified manual Reset to Defaults)
  makes the page re-read `getCurrentSettings` + `getCapabilities` for the
  originating adapter and repaint every card from that read
  (`tuningRevertRead` -> `resetStockIsProven`), clearing the applied
  markers and publishing the fresh snapshot to the store so a tab/card switch
  renders the hardware state instead of the pre-revert cache; an unreadable
  read paints unknown, never the old applied value. Durability stays native: the manual
  lease is written before the apply and cleared when the validation run passes,
  and the renderer never writes or clears the journal, so this page claims
  validation but never a durability it did not observe. Any supervised
  **non**-pass reverts the held tuning - LKG, or stock with a `revertError`
  note when no session LKG exists - whenever a pending same-device manual-apply
  lease proves the write is still live, including a window that never sampled
  (immediate unavailable, a refused workload start, an abort before the first
  tick). A pass never reverts (it records the LKG and completes the lease), an
  `onAbort:'none'` run never touches the owner, and a revert that cannot
  complete is `revertState:"failed"` with the lease kept for boot/shutdown,
  never `"reverted"`. Writes are serialized
  while the window is open, and every reply is bound to the originating device,
  apply generation and run id, so a stale answer cannot move a newer window.
  `pure/tuning-revert.ts` / `pure/journal-slot.ts` remain intentionally absent:
  the native lease replaced them. Monitoring never claims a revert the
  host did not report: the verdict row uses the live run or the saved report as
  one evidence source, and the stress dialog uses only the live run.
  **Session last-known-good (contract B3, host side):** a validation pass now
  records the tuple it exercised to `%APPDATA%\ArcPower\tuning-lkg.json`
  (`schemaVersion: 1`, one entry per canonical device key, LRU-bounded to 8,
  atomic sidecar replace, corrupt/future documents reported and never
  overwritten) before the manual lease is cleared, so a supervised
  `onAbort:'restore-lkg'` window reverts to the last tuning this session
  verified instead of the driver defaults. The restore is journal-first (a
  schema-2 manual lease carrying the tuple) and at most two `apply-settings`
  writes - scalars and fan mode, then the curve alone - verified against every
  recorded value; no same-session tuple (a previous session, an empty store, a
  corrupt document) selects stock and carries the reason in `revertError`. A
  failed record is logged and reported as `lkgError` and never fails the run.
  No bridge method, request field or journal schema changed; fake/fixture
  tested with no live GPU pass.
  The Auto Tuning modal sends `onAbort:'none'` on both the core and VF start
  paths (the runner owns recovery) and marks a run `validation` only when the
  TDR gate is genuinely safe and un-overridden (`autoOcValidationRun`); the
  TDR gate panel names the runner-owned restore. For an opted-in run
  (`onAbort !== 'none'`), recovery collection polls through `null` and late
  `running` replies until the host settles it (including the missing-baseline
  cancellation path), a cancelled run reads its post-cancel result, a settled
  poll outranks a pending push, and the known outcome is appended once at
  terminal-message assembly. A reported revert failure is shown on saved
  Stability badges regardless of the terminal verdict, with error styling
  driven by `data-revert-severity`; a reverted host result with no target is
  never given one. Renderer/mock only: until B1/B2 land the host may ignore
  `onAbort`/`validation` and omit the revert fields; no surface claims a
  revert, target, or validation it did not receive.
- Native tweak apply (`registry_catalog.rs`, `registry_apply_helper.rs`) owns
  `registry-catalog` and `registry-apply` in every non-mock Tauri run. The
  catalog response carries an `apply` capability block (available / elevated /
  reason) that the Tweaks page uses to disable actions a host cannot perform;
  an unelevated host keeps them enabled because the fixed helper elevates with
  one UAC prompt (`main.rs` routes every non-mock apply there, never to the
  compatibility path). The helper snapshots the prior values into
  `HKLM\SOFTWARE\ArcPower\Tweaks\<entry>` before writing; a failing step's
  result now carries its label, target and raw Win32 error, and a revert with
  nothing recorded is a read-only no-op that says so. `diagnostics-text`
  reports the elevation and the last apply with its resolved steps. The
  snapshot store handle opens with `KEY_QUERY_VALUE` - without it the capture
  path could not read its own marker and every TDR Enable failed at step 1
  with "Access is denied. (os error 5)". Fake/fixture tested; a live
  Enable+Revert remains the desktop gate (tests never write HKLM).
- Native fan-resume owns `fan-resume:get`/`fan-resume:set`, saved physical-GPU
  proof matching, and the read-back-verified fan restore after sleep. Records
  stay in the native `FanResume.json` store; mock runs are native brokerless
  and the fan-resume channels fail closed there, while unelevated non-mock runs
  use the same native hub.
- Native FPS provider (`fps_provider.rs` / `fps_presentmon.rs`) is the single
  foreground source for `fps-poll` (`main`/`overlay`), Stability, Arc Sleep and
  the per-game session collector: RTSS shared memory first (1.5 s stale bound
  unchanged), then the restored bundled `PresentMon64.exe` v2.5.1 console
  sidecar (lazy per-process spawn, ~500 ms window, 2.5 s stale horizon,
  name-based CSV with display cadence preferred; ETW requires elevation and an
  unelevated host degrades to null), then a null sample. There is no DXGI
  desktop-presentation fallback. PresentMon resources and the feature/third-
  party notices were updated for the sidecar.
- Native RTSS OSD owns the `RTSSSharedMemoryV2` slot, Classic text/color/
  position tags, the foreground FPS/frametime/API slot text, the embedded
  frametime graph, and the RTSS percentile rows for the RTSS renderer, plus the
  `overlay:get-state`/`overlay:toggle` channels. `fps-poll` for every role whose
  channel allow-list authorizes it (`main` and `overlay`) reads the native FPS
  provider above, which is what makes the Arc Power Overlay's FPS rows live. The
  earlier native branch served only `main`, so the software HUD's request fell
  through to the unavailable compatibility service and the row went dead; that
  defect is fixed. Electron's RTSS publisher runs with `sharedMemory:false` in
  normal Tauri runs.
- Native RTSS startup (`rtss_startup.rs`) owns the independent `ArcPowerRTSS`
  HKCU Run value and the persisted `rtssOnBoot` intent. Native RTSS profile/
  frame-limit control (`rtss_profile.rs`) loads `RTSSHooks64.dll` and owns the
  Vector2D OSD profile setup, global/per-game limits, ownership snapshots,
  restore tokens, conditional expected-state checks, shared limiter flags and
  read-back-verified rollback. Profile enumeration reads
  `<RTSS root>\Profiles\*.cfg` from disk (lowercase stems, RTSS built-ins
  `SaveMedia`/`QSV`/`VCE`/`NVENC`/`VCEAMF` excluded, missing directory empty,
  other read errors fail closed) and never calls RTSS `EnumProfiles`
  in-process: RTSS 7.3.5 `EnumProfiles` truncates its 64-bit `FindFirstFile`
  handle to 32 bits (`mov r15d, eax` at RVA `+0x80a93`) and faults with
  `0xC0000005` in `FindNextFileW`/RtlEnterCriticalSection once any profile
  `.cfg` exists. Constraint: never call RTSS `EnumProfiles` in-process;
  enumerate `Profiles\*.cfg` on disk instead. Follow-up: the host still loads
  `RTSSHooks64.dll` in-process; the JS path had worker isolation and
  `docs/rust-backend-migration.md:307` requires porting/preserving failure
  isolation (separate follow-up). Electron's `rtssFrameLimiter` uses
  `rtss-native-profile.js` in normal Tauri runs; the helper child stays the
  non-Tauri fallback. Externally edited profiles fail closed.
- Native game discovery (`game_scan.rs`) owns `games-scan`: bounded uninstall
  registry, Start Menu shortcut and running-process enumeration, the shared
  candidate gate, shell icon extraction and local poster/Steam-cache banners.
  The scan syncs the native game catalog authoritatively and is read-only.
  Installer/uninstaller/updater/redistributable binaries are rejected by the
  shared gate in both hosts: `unins*`, `uninstall*`, `uninst*`, `setup*`,
  `install*`, `*installer*`, `*updater*`, `*crashreport*`, `*crashhandler*`,
  `dxsetup`, `vcredist*`, `*redist*`, `dotnet*`, `directx*`, plus any path
  under `\redist\`, `\_commonredist\`, `\installer\` or `\uninstall\`.
  Candidate ranking (both hosts) is: non-`DisplayIcon` source, catalog
  display-name match, shallowest path below the registry install root, no
  `bin64\`/`support\`/`tools\` style folder, largest file, name resemblance,
  then helper suffix. A `DisplayIcon` path is retained only when it is the
  sole candidate. Stored associations whose executable is an installer are
  kept but reported in `game-catalog-list.attention`; Game Profiles names them
  instead of guessing, and the real executable must be added manually.
  `game-catalog-sync`, `game-profile-save` and `game-profile-delete` are native
  too. A live scan matched the Electron app/path output on the dev host;
  artwork/banner visual parity is still a desktop gate.
  `game-profile-capabilities` is native and reads the driver's 3D feature
  details (integrated/mobile, XeFG classifier, sharpening range); the live B580
  result matched Electron. `game-settings-save/delete` are native on the
  `ctlGetSet3DFeature` scope/feature layer with read-back verification, native
  RTSS ownership and compensating rollback. The write path is fake-driver
  tested and passed an approved live low-risk PGR save/delete (`lowLatency:
  off`) with scope/read-back verification; broader controls and rollback-under-
  failure still need matched live coverage.
- Native per-game session stats (`game_session_tracker.rs`,
  `game_session_store.rs`, `game_session_hub.rs`) own `game-session-list` and
  `game-session-latest`. The host tick enumerates running processes, matches
  each executable against the native catalog, follows one pid/birth identity
  for its whole process lifetime (backdated to `GetProcessTimes` creation,
  capped at the host start) and samples the native FPS provider (RTSS ->
  bundled PresentMon sidecar -> null) plus telemetry only while that process is
  foreground. It appends one summary per completed process
  (30 days / 1000 rows; no pid on disk); `focusMs` is additive and old rows
  without it keep their focused-duration meaning. Fake-seam tested; a live
  foreground session remains a desktop gate.
- Overlay layouts are version 2 per layout: `layoutVersion: 2` plus
  `rows[]` (id, stats, align, gap, offset) in both normalizers, with the flat
  `stats` mirror kept as the rows' union. Pre-v2 layouts migrate to the
  historical six-line stack; the selected layout's rows ride the HUD settings
  push and the HUD applies them as flex order/align/gap/translate, falling back
  to the six-line stack on any malformed payload. The Arc Power Overlay panel
  now consumes the same plan with six category blocks (FPS/chart, CPU, RAM, GPU,
  VRAM, API); VRAM is its own per-GPU section and the window size derives from
  the ordered section heights plus gaps and offset extents (336x426 default,
  never clipping a reorder or translate). `pure/overlay-capabilities.ts` is the
  renderer x capability matrix the settings page reads. Verified in the Electron
  mock (list, migrated default, editor preview, row editors, Arc Power section
  reorder and 336x681 -> 344x721 geometry growth); a live WebView2 HUD
  drag/save pass remains a desktop gate.
- Auto Tuning (formerly Auto-OC) for B-series ships as the renderer-run staged
  sweep plus a pure planning layer (`auto_oc.rs`: preflight refusals, step
  plan, journal validation, state machine), plus a durable
  `auto-oc-journal.json` whose pending record the native boot recovery restores
  through the identity-bound `BrokerHardware` before the profile apply; it
  blocks that apply only while the record stays unverified. The restore
  sequences its legs through the channels that accept them — the recorded
  temperature limit first through the broker-leased temperature lane (the
  direct apply channel declines every temperature payload), then, when a
  VF curve is recorded, verified zero core offsets, the curve alone, and
  the recorded scalars/fan — each leg read back before the journal clears,
  so a partial failure keeps the journal for an idempotent retry. A
  retained sweep journal also keeps the modal's starts blocked on either
  tab across close/reopen until that verified recovery clears it. The two
  live passes below are historical evidence from the core-only plan of that
  time (**75 s** steps, **150 MHz** cap); the shipped plan uses **20 s** core
  windows and a **175 MHz** cap (`pure/auto-oc.ts`). The first live pass on a
  B580 (2026-11-30, driver 32.0.101.9175) verified
  +25..+150 MHz in 25 MHz steps with a 75 s Stability stress test each, zero threshold
  breaches/WHEA, and a verified restore to 0 MHz; the verified 150 MHz profile
  was saved. A second pass on 2026-12-01 (Auto Tuning, B580) ran the full
  envelope - max PL (raw 114 / 247.4 W), +30 mV voltage, core +25..+150 MHz -
  with all six core steps passing real 75 s stress tests at 67-72 °C and clean
  WHEA/TDR/artifact; the **Auto Tuning** profile (core +150, PL 114,
  voltage +30, fan Auto) saved, the journal cleared and the stock tuple
  restored (offset 0, PL 100, voltage 0, mode stock). Its PL and voltage stages
  were SKIPPED because the interrupted prior run had already left max PL and
  +30 mV applied, so a clean staged run from stock remains the next live gate -
  do not claim PL/voltage-stage validation. Step-back, kill-during-setter,
  cancel and boot recovery remain unexercised live. The renderer is a Tuning
  Controls header **Auto Tuning**
  button that opens the compact `auto-oc-modal.ts` floating dialog (staged
  plan: PL = device maximum with a **5 s** stress test, +30 mV voltage or
  bounded negative sweep with a **5 s** stress test, core +25 MHz steps with a
  **20 s** window each and a **60 s** final validation; preflight chips, one
  progress table, the saved **Auto OC** profile); the entry renders in
  every build kind (release included) and its live run is gated by the native
  `auto-oc-gate`, which needs only elevation on a real host. A mock host stays
  a labelled, no-write preview. Live tuning in a release build is therefore
  enabled by default, with the preflight refusals, journal-before-apply,
  verified restore and bounded sweep unchanged. The runner treats any
  Stability `state !== 'running'` as terminal and only passes a step when
  `artifactChecks > 0`; a PL/voltage window that ends with zero artifact
  checks is retested once before it counts as inconclusive. A **terminal**
  artifact/WHEA/workload-hung - one whose window closed because the Stability
  run ended (`sessionEnded === true`, the runner's `softStepEnd` case) -
  inside a core-ramp window ends that step only: the last passing value goes
  to the 60 s validation and the row whose window never saw a fresh sample is
  marked "not tested". When the splice empties the passing list (the culprit
  was the first step) stock core is validated for 60 s and then the sweep
  **stops**: no VRAM or later stage runs, no profile is applied, the core stage
  is `held` (never `passed`), the phase is `failed`, and the message states
  that the device stopped reporting and that stock core was validated and the
  pre-sweep settings restored. A `workload-hung`/`workload-stalled` terminal
  in a standalone PL/voltage or final-validation soak is step-local on the same
  rule (`isAutoOcSlowWindowOutcome`): that step fails, the stage steps back and
  the sweep continues, instead of one slow window aborting the whole sweep. An
  artifact/WHEA counter read while the session is still `running` is not
  terminal evidence, so it aborts the sweep and restores the pre-sweep tuple,
  as do thermal/TDR/aborted/timeout/unavailable/no-workload. Saved profiles
  are named **Auto OC** (**Auto UV** for Undervolt), device-bound
  (`deviceKey`/`deviceName` + a device/offset scoped id); the legacy matcher in
  `components/auto-oc-modal.ts` reads the old **Auto Tuning** name only to
  migrate an existing profile; the active
  profile resolver and its deactivation patch live in
  `pure/active-profile.ts` because native activation writes both
  `activeProfileIds[deviceKey]` and the legacy scalar. A pending journal also
  blocks the compatibility boot paths: `src/main/auto-oc-journal.js` is a
  read-only sidecar probe (fail-closed) used by the window-path boot apply and
  the `--boot-apply` logon mode, on top of the native boot recovery
  (`NativeRecovery::admit(BootRecovery)` -> `reconcile_pending_journal_checked`)
  that restores the pending tuple first.
  VF Overclock (the per-point VF-curve lift) was removed from the renderer on
  2026-12-08 together with its planning module and runner; **Undervolt** (VF
  curve) and **Overclock** (core offset) remain. The removal is renderer-only -
  no backend, IPC, preload, fixture or schema change - and legacy curve-only
  profiles (`vfCurveAutoTuned:true`) still apply unchanged because the VF write
  is generic.

  Undervolt evidence contract (renderer, 2026-12-09): a shared Stability session
  hosts the walk, every candidate window is **24 s** (3 s settle kept), each
  VRAM rung is a **12 s** screen window (its coverage retest is 12 s too), and
  sessions ask for `probeInterval: 1` to record checks. The shared walk is not
  validation; each 60 s validation runs in its own `validation:true` session,
  enabling the TDR-policy and host load gates and LKG promotion.
  `vfUndervoltSessionSeconds` is computed from the
  real control flow (two baseline windows, three candidates
  (`AUTO_UV_TARGETS_MV` = [20, 40, 60]) and five VRAM steps, the
  `VF_UNDERVOLT_MAX_RETESTS` = 2 same-tuple allowance, the three-window
  step-back chain and three 60 s validation tuples = 754 s) and **asserted**
  under the host's 900 s cap instead of being truncated. A soft candidate
  failure (early session end, workload-error/stalled, artifact-error,
  not-stressing, coverage/load/reach) does NOT abort: the failed row keeps the
  native reason, the last passing UV (or stock UV when none passed) is
  restored, the ladder stops, and a fresh session hosts VRAM + the 60 s
  combined validation. TDR, driver-fault, WHEA, `sysman-*` and device-removed
  remain hard aborts. A row can PASS only
  with three kinds of evidence - a render-integrity check (0 checks =
  "unverified", never a silent pass), unique-DRAM throughput above the Auto-OC
  50 GB/s floor scaled for curve-sweep (`autoOcStressEvidence`), and a peak clock that
  reached the ACHIEVABLE reference `min(requestedRungMhz, baselinePeakMhz)`
  within 50 MHz (a requested curve point above the card's boost ceiling is not
  the bar; a window that cannot hold the clock the card reaches at stock is not
  credited; no usable baseline peak = unverified) - and a candidate or
  final-validation coverage-only failure spends one 60 s same-tuple retest,
  while a VRAM rung's probe shortfall alone is advisory (no error surfaced, no
  demotion, no step-back; its coverage retest is 12 s). A VRAM window that ends
  the session early is THAT STEP failing:
  the ladder reverts to the last passing VRAM value, proves it by read-back, and
  the 60 s combined validation runs on a fresh session. A
  terminal published before a window's own duration is not evidence, a VRAM step
  is credited only after its live read-back matches (and a failed step-back is
  fatal, never swallowed), and the combined curve+VRAM tuple is re-read before
  the save. A `baseline 1` abort of the
  slow-window class (`workload-hung`/`workload-stalled`/`workload-error`)
  cancels the dead session, starts a fresh one and retries baseline 1 ONCE;
  `tdr`, `driver-fault`, `artifact-error`, `whea` and `sysman-*` are never
  retried and still fail the run. Rows interpolate the native `abortReason`,
  `workloadError`, `workloadSubmits`, `workloadErrors` and
  `workloadThreadFinished` (absent fields simply drop out). `metrics.vramTempC`
  is shown on VRAM rows as report-only; nothing gates on it. No bridge method
  was added: the fields are additive on the existing status.

  Native load-profile coverage: `stability-run-start.loadProfile` is
  implemented end-to-end, with unchanged default `soak` and opt-in
  `curve-sweep` used throughout Undervolt. The host publishes clock-coverage
  evidence and fails validation closed when a sweep is unverified; the Electron
  mock `stability-pure.js` path is not extended. Evidence is native/renderer
  code and pure tests, not a live run. Proof that DVFS responds sufficiently
  remains pending a user-approved live stock validation.

  Host load gate (native, 2026-12-10): a `validation:true` run that ends
  `passed` is now re-verified in `stability_runtime::finish` before anything is
  promoted. A window with `checksPerSec < 4`, `workloadFramesInFlight < 2`, a
  unique-bytes rate under 60 % of the workload's own PLANNED rate
  (`workloadPlanUniqueBytesPerSec`, published with the status - no absolute
  floor), a mean board power under `VALIDATION_MIN_POWER_FRACTION` (0.35) of
  the APPLIED watts limit scaled by profile intensity (clamped to [0.25, 1.0],
  absent/NaN defaults to 1.0;
  `thresholdLimits.powerW` is judged only when a real limit was applied and
  not a fallback ceiling) or a mean utilization under 60 % - all measured over the
  run's own elapsed time, fail-closed when a figure is missing - aborts as
  `not-stressing` and records no LKG, so the manual-apply lease is NOT cleared
  (`record_lkg` / `clear_lease_on_validation_pass` only run for a `passed`
  verdict). The measured power and utilization floors are what close the
  padded window (a quarter of the plan at a quarter of the limit) that the old
  absolute 50 GB/s byte floor admitted. The renderer's coverage/load gates still apply, with the unique-byte floor
  scaled for curve-sweep. The interval-1 probe also became an
  asynchronous readback (ordered copies + a polled query + a map only after it
  signals, `PROBE_READBACK_SLOTS` = 2), so a probe no longer drains the submit
  ring; the run status and the report now carry `workloadProbeInterval` and
  `probeWaitMsMax` (plus `probeCoverage.probeInterval` / `probeWaitMsMax`) so a
  stalled-probe window is diagnosable from `stability.json` alone.

  Workload ring depth (native, 2026-12-10): `FRAMES_IN_FLIGHT` went 3 -> 6.
  Three in flight was the load cap, not just a scheduling buffer: the submit
  thread could not keep more than three submissions queued across a wake-up, so
  the engine drained between them and a live window delivered about a quarter of
  the plan. Six doubles the queued work (~6 x 156 ms at the planned period,
  ~0.94 s of tail). The stop path is sized to that ring:
  `PROBE_STOP_DRAIN_MS` 750 -> 1200 (the window-end readback is ordered behind
  every queued submission) and `WORKLOAD_STOP_DEADLINE` 2 s -> 3 s, so the
  drain and the join still fit and `stop()` never detaches a live submit
  thread.
- Debug builds accept `ARC_POWER_DEBUG_PORT=<port>` to open the main WebView2
  debugging port for developer hardware runs; release builds ignore it.
- Auto Tuning ships enabled on **Intel Arc B570 and B580 only** (renderer
  model gate, 2026-12-09: `autoTuningModelOf` in `pure/auto-oc-gate.ts` reads
  the adapter name, then the B580 PCI id `0xE20B`). Every other family hides
  the entry and shows the one-line requirement note; the modal preflight and
  the Profiles "Re-run Auto Tuning" action share the same gate. The modal's
  mode tabs are **Overclock** / **Undervolt** (internal `core` / `vf`), each
  with one **Auto Tuning** run CTA. The entry renders in release and
  debug builds and the live staged sweep runs when the host is elevated; a mock
  host offers a labelled no-write preview. The old `ARC_POWER_AUTO_OC_PREVIEW`
  and `ARC_POWER_AUTO_OC_LIVE` build/runtime flags, the `option_env!` wiring
  and the `AUTO_OC_LIVE_SWEEP_ENABLED = false` marker were removed on
  2026-12-05. What still protects the user is unchanged: preflight refusals,
  the durable journal written before each apply (and the boot apply blocked
  while it is pending), read-back verification with fail-closed restore, a
  bounded step/stress-test budget, and abort on thermal/TDR/WHEA/artifact evidence.
- Auto Tuning result review (renderer, 2026-12-16): a successful run now ends
  with `resultReady` instead of an immediate profile save. The tested tuple
  stays live and the recovery journal stays retained until the user decides in
  the **Auto Tune Result** fly-in rendered above the dialog
  (`components/auto-oc-apply-flyin.ts`): **Apply Auto Tune** (tested tuple),
  **Apply Safe Auto Tune** (one tuner step safer, not re-tested) or
  **Dismiss** (restores the baseline captured before the run). The fly-in reads
  one immutable `RunSnapshot` deep-cloned at run start (units, caps, plan,
  baseline, start mode, pre-run VRAM) and keeps the Auto Tuning panel
  `inert`/`aria-hidden` while it is open. The comparison and step-back math is
  the pure `pure/auto-tuning-apply.ts` (rows Setting/Stock/Apply/Safe; safe
  steps core and VRAM one step, clamps at stock 0 MHz and the pre-run VRAM
  clock, copies power limit and voltage unchanged, and refuses a VF step
  beyond the -800 mV product floor). Both runner intake paths (core and VF)
  carry the deferred fields. A mock host is preview-only: both the Overclock and
  the Undervolt preview open the fly-in with both apply actions disabled, and
  Dismiss closes it without a write.
- Native recording owns the Ascent engine (`recording_engine.rs`), capture
  settings/runtime leases, video and Instant Replay lifecycle, replay save with
  verified duration bounding, APM sampling, markers, editor jobs
  (`recording_editor.rs`), recording hotkeys (`recording_hotkeys.rs`) and the
  command hub (`recording_hub.rs`). It persists clip metadata through the
  native recording store and pushes `recording:state`/`recording:settings`
  directly to WebView windows. Screenshot capture is native too (GDI display /
  PrintWindow window capture encoded by bundled FFmpeg); the recording hotkey
  no longer relays through Electron. Native `startup-get`/`startup-set` own the
  dev Run key and packaged logon task. Both kinds may register startup; a
  disposable location (temp, build-artifact folder, removable or network drive)
  is refused with a user-facing reason and a `warning` token, and launch-time
  reconcile re-points a moved or dead registration at the running build and
  reports a task taken over from a live copy as `repossessed`; the explicit
  Settings removal action saves both startup intents off instead. The
  startup guard, reconcile and unelevated diagnostic witness are fixture-tested;
  a real logon/reboot pass and the NSIS cleanup of the stale HKCU key remain
  owner-approved desktop checks, run per
  `docs/manual-verification/startup-and-boot-apply.md`, which also covers the
  launch-time retirement of the legacy `ArcPowerBootApply` task.
- Native recording playback owns clip listing, opaque clip URLs, deletion,
  range-capable streaming over `arc-power-media`, and cached FFmpeg thumbnails.
- GPU apply is native for elevated applies: scalar V2 controls, fan
  auto/curve/fixed, GPU lock, custom VF curves and waiver acceptance. Listed
  cards use the native device-limits finalization; advanced PL/TL above the
  stock DriverStore ceiling route through the bundled 2023 runtime when the
  value is at most 315 W, and >315 W uses the native Sysman sustained/burst
  pair. Negative Alchemist voltage is wired through the BDF-matched Sysman
  frequency target sequence (mode -> frequency -> voltage, -200 mV write floor,
  waiver required, read-back verified); it is mock-tested but not live-verified.
  The exposed voltage floors follow the family split: Alchemist (A-series)
  -200 mV in both Stock and Advanced (unstable beyond that; main clamps the
  same value), Battlemage (B-series) -500 mV Stock / -800 mV Advanced.
  Positive/zero Alchemist voltage clears a stale Sysman offset before the IGCL
  write. Renderer profile applies and selected tray profile activations are
  native in elevated non-mock runs (host_apply.rs + main.rs); a successful
  activation persists the resolved physical GPU mapping and rebuilds the tray.
  Tray apply-active compatibility requests still plan every active GPU profile
  before any setter, and one unproven entry keeps the whole request broker-owned
  so nothing is applied twice. Boot applies are now native in the
  same way (`host_boot_apply` shares the tray coordinator and honours ocOnBoot);
  the broker is launched with `ARC_POWER_NATIVE_BOOT_APPLY=1` and main.js skips
  its window-path boot apply so no GPU is written twice. The legacy short-lived
  `--boot-apply` process still delegates. Unelevated hosts and Electron-internal
  applies also use the broker. The shared
  `Local\ArcPower-GPU-Apply-v1` mutex serializes both writers; abandoned owners
  are recovered.
- OBS stream status/connect/scenes/start/stop/mic/ducking is native over
  WebSocket, using the native DPAPI credential store.
- The bundled 2023 runtime V1 power/temperature core and advanced/listed apply
  routing are native and mock-tested (`legacy_igcl`). The A380 Advanced 75 W
  guarded V1 ceiling is user-confirmed working on live A380 hardware (reported
  2026-12-30); no probe log or detail is recorded in this reference.
- Level Zero Sysman power-pair and voltage-target read/write are native
  (`sysman`, `sysman_power`, `sysman_voltage`), BDF-matched and mock-tested.
- Fan apply is mock-tested and uses the same table/fixed/default setters already
  exercised by the approved reversible fan probe. VF is live-verified, including
  driver-normalized read-back and restore.
- GPU write safety (Tier A batch 2, fake/mock tested only): a VF write whose
  post-write read-back is unstable, invalid, divergent or upward now writes the
  captured LIVE curve back once and re-verifies it; when the compensation cannot
  be proven the result is `cleanup-pending`, carries the curve the driver
  reports (`residualCurve`) and marks `stateMayHaveChanged` so retry and fallback
  paths stay gated, never a bare error. The legacy curve+offsets
  bracket reports `cleanup-pending` naming the applied curve and unverified
  offsets instead of a bare dependency error. Sysman voltage writes derive the
  setter scale from the just-read target when frequency capabilities are absent
  and refuse the write when neither signal establishes mV vs V, and any
  mid-sequence setter/read-back failure now disables the OC mode it enabled
  (`set_mode(0)`, verified by a clear offset read; `cleanup-pending` otherwise).
  The IGCL fan table clamps to the ABI's 32 slots and the apply refuses a curve
  that cannot fit instead of indexing past the array. The bundled 2023
  temperature getter's 90/0/unavailable sentinel now returns
  `ok:false, errorCode:"readback-unverified", verification:"unverified"` with
  the actual sentinel in `readBackSentinel` (the requested value is never
  echoed); the Tuning card renders it as "Unverified" with a warn toast. The
  compensation writes themselves stay hardware-unverified, and the Electron
  dev-path `old-igcl.js` still reports its legacy "accepted-write" shape until
  mock parity is ported.
- Do not run live Alchemist voltage writes without explicit approval and a
  verified restore to the original offset.
- Native capability reads consume Electron's successful fan-probe cache and
  defer to the broker when it is missing, so the two hosts never probe the same
  fan concurrently.
- Stability Lab fault lanes (code-complete, mock/fixture-tested, hardware
  unverified): `stability_whea` runs ONE PowerShell event-log query per poll
  that returns WHEA records (filtered to this run's GPU by
  `VEN_xxxx&DEV_xxxx` from `PrimaryDeviceName` — an unrelated root-port record
  no longer aborts a GPU run) and Display driver-fault events (4101/4097/4113/
  4115, plus 4109) newer than a Display `EventRecordID` baseline captured at
  run start. 4106/4107 are recovery notices and never count. The report reason
  tokens are `driver-fault` (Display evidence: id, recordId, time, raw
  message) and `whea` (attributed WHEA records). `stability_sysman` polls
  read-only `zesDeviceGetState` (reset bit 0 = wedged, bit 1 = repair,
  `repaired`) and `zesMemoryGetState` at 1 s for the run's BDF; a reset
  requirement aborts with `sysman-reset-required` and names the BDF. A lane
  that cannot read reports `available:false` and makes the verdict
  `unavailable` (never passed, never failed). An interface the driver does
  not implement (`ZE_RESULT_ERROR_UNSUPPORTED_VERSION`/`..._FEATURE`,
  unsupported size/enumeration, or Sysman not available) is classified as
  `status:"unsupported"`, recorded in the report and degrades only the lane:
  a clean workload/WHEA/artifact run can still pass. Degraded/critical
  `zesMemoryGetState` health remains a genuine fault and aborts with
  `sysman-memory-degraded`. The report also carries
  `workloadFramesInFlight`, `workloadSweepPasses` and
  `workloadBandwidthBytesPerSec` from the live workload.
  `workloadBandwidthBytesPerSec` accumulates **issued** traffic (every blend
  and sweep pass, L2 hits and re-reads included), so it is not DRAM throughput
  and can read above the B580's ~456 GB/s peak; status and report make that
  explicit with `workloadBandwidthBasis: "issued"`. The additive
  `workloadUniqueBytes`/`workloadUniqueBytesPerSec` pair counts each
  distinct target once per submission, derived from the plan rather than from
  counters, which is the figure comparable to DRAM;
  `workloadUniqueBytesExceedsPeak` flags a unique rate above the published
  `workloadPeakBytesPerSec` instead of letting it read as a measurement.
  Persisted reports aggregate `vramTempC` in `metricStats` alongside
  `powerW`, `currentTempC`, the clocks and utilization (null samples are
  skipped; an all-null aggregate is omitted), so VRAM thermals are reviewable
  from the saved report alone; the run's last measured value is also flat as
  `vramTempC` next to `vramTempSource`. The probe's blocking staging-texture
  `Map` drains the queue and freezes `workloadSubmits`/`artifactChecks` for
  its duration, so the workload now publishes `workloadProbeInFlight` and
  `workloadProbeWaitMs`; the `workload-stalled` watchdog skips that drain
  while the wait stays inside the 5 s probe budget and still aborts once it is
  exceeded (a `Map` that never returns). The probe is additionally time-bound:
  it runs on the submission countdown or when 1500 ms passed since the last
  recorded check, so a slow submission cadence cannot starve a window of
  checks. Both keys are additive on the live status and the persisted report.
  The probe is a **DRAM** probe, not an L2 one: four verification targets are
  excluded from the sweep, the copies, the clears and the blend rotation, the
  band is written by a band-height pass, and it is read back two submissions
  later (one full ~40 GiB sweep of traffic in between). One blocking `Map`
  reads four lagged bands (3 MiB); `probeCoverage` keeps `checks`/
  `checksPerSec`/`windowSec`, adds `elapsedSec` (the rate is measured over
  elapsed time, so an aborted run is no longer 0.0/s) and the residency evidence
  `mode: "lagged-dram"`, `lagSubmissions`, `bandsPerCheck` and
  `verificationTargets`. A second, 64 KiB blocking `Map` reads an **exact-ALU
  compute oracle**: a 256x64 `R8G8B8A8_UINT` target drawn by a pure `uint`
  chain over `SV_Position.xy` and a per-check seed, copied `UINT -> UINT`
  with `CopyResource` into its own UINT staging texture (D3D11 has no legal
  UINT -> UNORM copy, so it can never share the band staging) and compared
  byte-exactly with the CPU's recomputation. A failed readback is a workload
  failure, never a mismatch. This is what makes an undervolt/compute miscompute observable:
  the band only ever proved memory-write integrity, while the previously
  never-read ALU result could be wrong with no artifact. `probeCoverage` carries
  `computeOracle: "exact-alu" | "not-measured"` and `aluBands`, the live status
  carries `workloadProbeComputeOracle`, and a `not-measured` report means the
  allocation built no oracle - a pass is memory evidence only, never ALU
  evidence. A DXGI TDR remains
  the primary reason; Display evidence is corroboration. No reset/diagnostics
  API and no ETW session is ever created. The read-only Sysman probe (`zesInit`, BDF
  match, `zesDeviceGetState`, `zesMemoryGetState().health`) is DEFERRED with
  all live-GPU work, so no probe values are recorded yet.
- The Stability workload is saturated: three event queries in a ring replace
  the single submission fence and a streaming sweep phase reads the whole
  resident set, so the live B580 60 s stock run moved from 42% to ~96% mean
  utilisation and from ~2.4 GB to ~11.6 GB of the 12 GB card. The power gate
  compares 114% of the reported board power in watts (247.4 W on the B580's
  217 W limit) instead of comparing watts with a percentage; with no watt base
  the gate is skipped and the report states it. `--ui-verify` is retired with
  the Electron host; `--mock` runs the native, brokerless host (`run-tauri.ps1
  -Mock`), and WebView2 UI verification uses the CDP driver
  `src-tauri/tests/webview2/verify.mjs` against native `--mock`. Mock coverage
  gaps are the channels documented in `docs/electron-removal-plan.md`
  (recording media/editor, `profiles-settings-save`, startup, overlay layouts,
  `stream-*`, Intel driver, postprocess, RGB writes, tweaks apply). The
  advanced-overlay hub is native in mock too (default off, inert hotkey,
  isolated root required).
- Documentation correction, 2026-12-08: the screen post-processing and Graphics
  bullets above contradicted each other about sharpening. They describe two
  different surfaces — `postprocess_sharpening.rs` owns the separate
  `ArcPower.ScreenSharpen.exe` overlay/ASR helper, while `graphics.rs` owns the
  IGCL 3D feature-7 driver setter (in-process, de-wired from the Graphics page).
  Both screen effects are open in the production native Tauri build
  (`allow_capture_overlay: true`, `allow_asr_capture: true`) for all users,
  with the RTSS compatibility profile check gating every new helper spawn; the
  non-mock Electron entry also enables them. The overlay's
  composition/VRR/frame-pacing impact was measured in the 2026-12-29 FG-off
  baseline (`Composed: Flip` for game and helper; helper display-change coverage
  68.5% vs game 99.8%); live A/B with the new helper is pending.
