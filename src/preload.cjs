// Arc Power - sandboxed preload bridge (CommonJS: sandboxed preloads cannot
// be ESM). Exposes a typed, whitelisted surface to the renderer; every
// channel is validated in src/main/ipc-core.js before reaching the backend.

const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('arcPower', {
  health: () => ipcRenderer.invoke('health'),
  listDevices: () => ipcRenderer.invoke('list-devices'),
  // M29: device identity carries the session id plus durable PCI/BDF key.
  deviceGet: () => ipcRenderer.invoke('device-get'),
  // M151: read-only automatic startup focus (display-driving dGPU first).
  devicePreferredGet: () => ipcRenderer.invoke('device-preferred-get'),
  deviceSelectionGenerationGet: () => ipcRenderer.invoke('device-selection-generation-get'),
  deviceSet: (selection) => ipcRenderer.invoke('device-set', selection),
  // M31: the Advanced Overlay requests a durable-key switch; the main
  // renderer owns the actual telemetry/persistence flow.
  deviceSelectionRequest: (deviceKey) => ipcRenderer.invoke('device-selection-request', deviceKey),
  deviceSelectionPush: (payload) => ipcRenderer.invoke('device-selection-push', payload),
  getCurrentSettings: (deviceId) => ipcRenderer.invoke('get-current-settings', deviceId),
  getCapabilities: (deviceId) => ipcRenderer.invoke('get-capabilities', deviceId),
  // M17f: the sysman PL2 read-out ({ sustainedW, burstW, peakW } when the
  // sysman layer answers, null when absent - the power-limit card's PL2
  // line). M17f (step-4 N2): DEVICE-SCOPED like every read channel (the
  // domain is per-device).
  powerLimitsRead: (deviceId) => ipcRenderer.invoke('power-limits:read', deviceId),
  // The negative Alchemist voltage offset is exposed by Sysman, not by the
  // IGCL-backed getCurrentSettings() state read.
  voltageOffsetRead: (deviceId) => ipcRenderer.invoke('voltage-offset:read', deviceId),
  // M8 (the Graphics tab): the 3D-feature surface - the page's ONLY IPC
  // surface (the dedicated graphics apply path - NOT the OC apply-routing
  // machinery: 3D features have no OC waiver).
  graphicsGet: (deviceId, expectedDeviceKey) => ipcRenderer.invoke('graphics:get', deviceId, expectedDeviceKey),
  arcSleepBaseCapGet: (deviceId, expectedDeviceKey) => ipcRenderer.invoke('arc-sleep-base-cap-get', deviceId, expectedDeviceKey),
  graphicsApply: (deviceId, settings, expectedDeviceKey) => ipcRenderer.invoke('graphics:apply', deviceId, settings, expectedDeviceKey),
  postprocessSharpeningGet: () => ipcRenderer.invoke('postprocess-sharpening:get'),
  postprocessSharpeningSet: (value) => ipcRenderer.invoke('postprocess-sharpening:set', value),
  postprocessSharpeningWindowSelect: () => ipcRenderer.invoke('postprocess-sharpening:select-window'),
  postprocessSharpeningWindowStop: () => ipcRenderer.invoke('postprocess-sharpening:stop-window'),
  postprocessSharpeningHotkeyGet: () => ipcRenderer.invoke('postprocess-sharpening:hotkey-get'),
  postprocessSharpeningHotkeySet: (accelerator) => ipcRenderer.invoke('postprocess-sharpening:hotkey-set', accelerator),
  arcSuperResolutionGet: () => ipcRenderer.invoke('arc-super-resolution:get'),
  arcSuperResolutionSet: (value) => ipcRenderer.invoke('arc-super-resolution:set', value),
  onPostprocessGlobalSettingsUpdated: (callback) => {
    const listener = (_event, update) => callback(update);
    ipcRenderer.on('postprocess-global-settings:updated', listener);
    return () => ipcRenderer.removeListener('postprocess-global-settings:updated', listener);
  },
  onPostprocessSharpeningStatus: (callback) => {
    const listener = (_event, status) => callback(status);
    ipcRenderer.on('postprocess-sharpening:status', listener);
    return () => ipcRenderer.removeListener('postprocess-sharpening:status', listener);
  },
  // M10b (the Graphics "Display" view): the display-output surface - the
  // Graphics page's Display-view IPC (the dedicated display apply path -
  // NOT the OC apply-routing machinery: display settings have no OC
  // waiver). displayApply targets ONE display by the stable physical
  // displayKey from the display:get payload.
  displayGet: (deviceId, expectedDeviceKey) => ipcRenderer.invoke('display:get', deviceId, expectedDeviceKey),
  displayApply: (deviceId, request) => ipcRenderer.invoke('display:apply', deviceId, request),
  // M4O: the third arg carries apply options - { profileApply: true } marks
  // a PROFILE apply (the Profiles-page Apply button), which skips the
  // OC-mode gate (the mode is the interactive slider gate ONLY).
  applySettings: (deviceId, settings, opts) => ipcRenderer.invoke('apply-settings', deviceId, settings, opts),
  fanResumeGet: (payload) => ipcRenderer.invoke('fan-resume:get', payload),
  fanResumeSet: (payload) => ipcRenderer.invoke('fan-resume:set', payload),
  onFanResumeStatus: (callback) => {
    const listener = () => callback();
    ipcRenderer.on('fan-resume:status', listener);
    return () => ipcRenderer.removeListener('fan-resume:status', listener);
  },
  resetToDefaults: (deviceId) => ipcRenderer.invoke('reset-to-defaults', deviceId),
  recoveryTransaction: (deviceId, request) => ipcRenderer.invoke('tuning-recovery-transaction', deviceId, request),
  waiverGet: (deviceId) => ipcRenderer.invoke('waiver-get', deviceId),
  // The native handler validates deviceId AND uses expectedTarget for its
  // same-target proof in Installed/Portable builds (it refuses when identity
  // is unavailable), so the preload must forward it. Callers that have no
  // target yet keep the one-argument form.
  waiverAccept: (deviceId, expectedTarget) => (expectedTarget === undefined
    ? ipcRenderer.invoke('waiver-accept', deviceId)
    : ipcRenderer.invoke('waiver-accept', deviceId, expectedTarget)),
  telemetryStart: (deviceId, options) => ipcRenderer.invoke('telemetry-start', deviceId, options),
  telemetryLatest: (deviceId) => ipcRenderer.invoke('telemetry-latest', deviceId),
  // Basic Overlay secondary adapters; the selected main-device lane remains
  // owned by telemetryStart.
  overlayTelemetryStart: (deviceIds) => ipcRenderer.invoke('overlay-telemetry-start', deviceIds),
  overlayResize: (deviceCount) => ipcRenderer.invoke('overlay-resize', deviceCount),
  telemetryStop: (deviceId, options) => ipcRenderer.invoke('telemetry-stop', deviceId, options),
  stabilityRunStart: (payload) => ipcRenderer.invoke('stability-run-start', payload),
  stabilityRunStatus: (runId) => ipcRenderer.invoke('stability-run-status', runId),
  stabilityRunCancel: (runId, options) => options === undefined
    ? ipcRenderer.invoke('stability-run-cancel', runId)
    : ipcRenderer.invoke('stability-run-cancel', runId, options),
  // Answer a run/generation-bound liveness challenge. An ack proves the
  // runner is alive, not that the window was stable.
  stabilityRunLivenessAck: (acknowledgement) =>
    ipcRenderer.invoke('stability-run-liveness-ack', acknowledgement),
  stabilityReportsList: () => ipcRenderer.invoke('stability-reports-list'),
  stabilityReportLatest: () => ipcRenderer.invoke('stability-report-latest'),
  overlayLayoutsList: () => ipcRenderer.invoke('overlay-layouts-list'),
  overlayLayoutSave: (layout) => ipcRenderer.invoke('overlay-layout-save', layout),
  overlayLayoutRename: (payload) => ipcRenderer.invoke('overlay-layout-rename', payload),
  overlayLayoutSelect: (id) => ipcRenderer.invoke('overlay-layout-select', id),
  overlayLayoutDelete: (id) => ipcRenderer.invoke('overlay-layout-delete', id),
  streamStatus: () => ipcRenderer.invoke('stream-status'),
  streamConnect: (payload) => ipcRenderer.invoke('stream-connect', payload),
  streamDisconnect: () => ipcRenderer.invoke('stream-disconnect'),
  streamScenes: () => ipcRenderer.invoke('stream-scenes'),
  streamSceneSet: (payload) => ipcRenderer.invoke('stream-scene-set', payload),
  streamStart: () => ipcRenderer.invoke('stream-start'),
  streamStop: () => ipcRenderer.invoke('stream-stop'),
  streamMicrophoneMute: (payload) => ipcRenderer.invoke('stream-microphone-mute', payload),
  streamDuck: () => ipcRenderer.invoke('stream-duck'),
  streamDuckRestore: () => ipcRenderer.invoke('stream-duck-restore'),
  registryCatalog: () => ipcRenderer.invoke('registry-catalog'),
  registryApply: (entryId, action) => ipcRenderer.invoke('registry-apply', entryId, action),
  startupGet: () => ipcRenderer.invoke('startup-get'),
  startupSet: (enabled) => ipcRenderer.invoke('startup-set', enabled),
  rtssStartupGet: () => ipcRenderer.invoke('rtssStartupGet'),
  rtssStartupSet: (enabled) => ipcRenderer.invoke('rtssStartupSet', enabled),
  sysinfo: () => ipcRenderer.invoke('sysinfo:get'),
  // Explicit one-shot read-only Intel-driver PCIe state query. Never polled.
  pcieCheckLink: (request) => ipcRenderer.invoke('pcie:check-link', request),
  // M17d: the vendor-lane static info ({ vramBytes, computeCores } - the
  // no-Intel dashboard VRAM/Compute rows' source; honest nulls when no
  // vendor adapter resolves). No payload.
  vendorInfo: (deviceId) => ipcRenderer.invoke('vendor-info:get', deviceId),
  // M4-D: the integrated-title-bar window controls (no payload - the
  // channels assert it in main).
  windowMinimize: () => ipcRenderer.invoke('window-minimize'),
  windowMaximizeToggle: () => ipcRenderer.invoke('window-maximize-toggle'),
  windowClose: () => ipcRenderer.invoke('window-close'),
  // M4-H: the sidebar GitHub link - opens the URL in the default browser
  // via shell.openExternal (STRICTLY validated in ipc-core.js: https: +
  // github.com + the /YamsSE/Arc-Power path).
  openExternal: (url) => ipcRenderer.invoke('open-external', url),
  // RGB MVP: the renderer supplies only a vendor key, never a path or URL;
  // the native seam resolves the app (or its fixed page) host-side.
  rgbVendorStatus: (vendor) => ipcRenderer.invoke('rgb-vendor-status', vendor),
  rgbVendorOpen: (vendor) => ipcRenderer.invoke('rgb-vendor-open', vendor),
  // Intel A770 LE native RGB: no path/serial ever crosses the bridge;
  // the native seam enumerates the controller host-side.
  intelRgbStatus: () => ipcRenderer.invoke('intel-rgb-status'),
  intelRgbSet: (payload) => ipcRenderer.invoke('intel-rgb-set', payload),
  intelRgbEffectPlay: (payload) => ipcRenderer.invoke('intel-rgb-effect-play', payload),
  intelRgbEffectStop: () => ipcRenderer.invoke('intel-rgb-effect-stop'),
  intelRgbEffectStatus: () => ipcRenderer.invoke('intel-rgb-effect-status'),
  // Intel LE RGB profiles live in Arc Power (host sidecar), never on
  // the card; these wrappers carry names/zones only, no file paths.
  rgbProfileList: () => ipcRenderer.invoke('rgb-profile-list'),
  rgbProfileSave: (payload) => ipcRenderer.invoke('rgb-profile-save', payload),
  rgbProfileRename: (payload) => ipcRenderer.invoke('rgb-profile-rename', payload),
  rgbProfileDelete: (payload) => ipcRenderer.invoke('rgb-profile-delete', payload),
  rgbProfileSetStartup: (payload) => ipcRenderer.invoke('rgb-profile-set-startup', payload),
  intelDriverUpdateCheck: () => ipcRenderer.invoke('intel-driver-update-check'),
  intelDriverLibrary: (kind) => ipcRenderer.invoke('intel-driver-library', kind),
  intelDriverRelease: (kind, version) => ipcRenderer.invoke('intel-driver-release', kind, version),
  openIntelDriverDownloadPage: (kind, version) => ipcRenderer.invoke('intel-driver-download-page-open', kind, version),
  intelDriverDownloadStatus: (kind, version) => ipcRenderer.invoke('intel-driver-download-status', kind, version),
  intelDriverDownloadActive: () => ipcRenderer.invoke('intel-driver-download-active'),
  intelDriverDownloadStart: (kind, version, acceptedIntelLicense) => ipcRenderer.invoke('intel-driver-download-start', kind, version, acceptedIntelLicense),
  intelDriverDownloadCancel: (kind) => ipcRenderer.invoke('intel-driver-download-cancel', kind),
  intelDriverDownloadDelete: (kind, version) => ipcRenderer.invoke('intel-driver-download-delete', kind, version),
  intelDriverInstall: (kind, version) => ipcRenderer.invoke('intel-driver-install', kind, version),
  driverInfo: () => ipcRenderer.invoke('driver-info'),
  appVersion: () => ipcRenderer.invoke('app-version'),
  /** Diagnostic snapshot for the error-toast "Copy diagnostics" action. */
  diagnosticsText: () => ipcRenderer.invoke('diagnostics-text'),
  /** Copy arbitrary text with the native clipboard writer. */
  clipboardCopyText: (text) => ipcRenderer.invoke('clipboard-copy-text', text),
  // M4-E: distribution kind - 'installed' | 'portable' | 'dev'
  // (the Settings start-with-Windows hint differentiates by it).
  appBuildInfo: () => ipcRenderer.invoke('app:build-info'),
  // M52: clear only ArcPowerCache, then relaunch with --clear-cache.
  appClearCacheAndRestart: () => ipcRenderer.invoke('app:clear-cache-restart'),
  appMaintenanceAndRestart: (action) => ipcRenderer.invoke('app:maintenance-restart', action),
  // M4N (A.1): the window-path boot apply's outcome ({ ok, detail, at } or
  // null when no boot apply ran this session) - the dashboard OC Status row
  // reads it at boot.
  bootApplyOutcome: () => ipcRenderer.invoke('boot-apply-outcome'),
  appElevated: () => ipcRenderer.invoke('app-elevated'),
  ocModeGet: (deviceId) => ipcRenderer.invoke('oc-mode-get', deviceId),
  ocModeSet: (ocMode, deviceId, deviceKey, expectedCurrentMode) => ipcRenderer.invoke('oc-mode-set', ocMode, deviceId, deviceKey, expectedCurrentMode),
  advancedModeAcceptedGet: () => ipcRenderer.invoke('advanced-mode-accepted-get'),
  advancedModeAcceptedSet: () => ipcRenderer.invoke('advanced-mode-accepted-set'),
  fpsPoll: (deviceId) => ipcRenderer.invoke('fps-poll', deviceId),
  // M4-D2/M4J: append one full telemetry sample as an aligned fixed-width
  // line (Log to file - monitor-YYYYMMDD.txt).
  monitorLogAppend: (sample) => ipcRenderer.invoke('monitor-log-append', sample),
  monitorLogChooseFolder: () => ipcRenderer.invoke('monitor-log-choose-folder'),
  profilesList: () => ipcRenderer.invoke('profiles-list'),
  profilesSave: (profile) => ipcRenderer.invoke('profiles-save', profile),
  profilesUpdateSettings: (request) => ipcRenderer.invoke('profiles-update-settings', request),
  profilesActivateSnapshot: (profile, deviceId, deviceKey) => ipcRenderer.invoke('profiles-activate-snapshot', profile, deviceId, deviceKey),
  profilesDelete: (id) => ipcRenderer.invoke('profiles-delete', id),
  profilesRename: (id, name) => ipcRenderer.invoke('profiles-rename', id, name),
  profilesSettingsSave: (patch) => ipcRenderer.invoke('profiles-settings-save', patch),
  arcSleepStateGet: () => ipcRenderer.invoke('arc-sleep-state-get'),
  profilesExport: () => ipcRenderer.invoke('profiles-export'),
  profilesImport: (payload) => ipcRenderer.invoke('profiles-import', payload),
  profilesExportFile: () => ipcRenderer.invoke('profiles-export-file'),
  profilesImportFile: () => ipcRenderer.invoke('profiles-import-file'),
  // Developer-only Auto-OC gate and live-sweep journal (native host only).
  autoOcGate: () => ipcRenderer.invoke('auto-oc-gate'),
  recoveredRetestStatus: () => ipcRenderer.invoke('recovered-retest-status'),
  startRecoveredRetest: (request) => ipcRenderer.invoke('recovered-retest-start', request),
  autoOcJournalGet: () => ipcRenderer.invoke('auto-oc-journal-get'),
  autoOcJournalWrite: (journal) => ipcRenderer.invoke('auto-oc-journal-write', journal),
  autoOcJournalClear: (options) => options === undefined
    ? ipcRenderer.invoke('auto-oc-journal-clear')
    : ipcRenderer.invoke('auto-oc-journal-clear', options),
  driverMonitorStatus: () => ipcRenderer.invoke('driver-monitor-status'),
  driverMonitorCheck: () => ipcRenderer.invoke('driver-monitor-check'),
  gamesScan: () => ipcRenderer.invoke('games-scan'),
  gameCatalogList: () => ipcRenderer.invoke('game-catalog-list'),
  gameSessionList: () => ipcRenderer.invoke('game-session-list'),
  gameSessionLatest: () => ipcRenderer.invoke('game-session-latest'),
  gameCatalogAdd: () => ipcRenderer.invoke('game-catalog-add'),
  gameProfileCapabilities: (deviceId, exePath) => ipcRenderer.invoke('game-profile-capabilities', deviceId, exePath),
  gameCatalogSync: (apps) => ipcRenderer.invoke('game-catalog-sync', apps),
  gameSettingsSave: (settings) => ipcRenderer.invoke('game-settings-save', settings),
  gameSettingsDelete: (settings) => ipcRenderer.invoke('game-settings-delete', settings),
  gameProfilesList: () => ipcRenderer.invoke('game-profiles-list'),
  gameProfileSave: (association) => ipcRenderer.invoke('game-profile-save', association),
  gameProfileDelete: (association) => ipcRenderer.invoke('game-profile-delete', association),
  trayRebuild: () => ipcRenderer.invoke('tray-rebuild'),
  // M99: Recording control stays main-owned. Clip playback uses an
  // opaque id resolved by the privileged arc-power-media protocol.
  recordingSettingsGet: () => ipcRenderer.invoke('recording-settings-get'),
  recordingSettingsSave: (patch) => ipcRenderer.invoke('recording-settings-save', patch),
  recordingRuntimeAcquire: () => ipcRenderer.invoke('recording-runtime-acquire'),
  recordingRuntimeRelease: () => ipcRenderer.invoke('recording-runtime-release'),
  recordingRuntimeProbe: () => ipcRenderer.invoke('recording-runtime-probe'),
  recordingStatus: () => ipcRenderer.invoke('recording-status'),
  recordingStart: () => ipcRenderer.invoke('recording-start'),
  recordingStop: (mode) => ipcRenderer.invoke('recording-stop', mode),
  recordingReplayStart: () => ipcRenderer.invoke('recording-replay-start'),
  recordingAutoStart: () => ipcRenderer.invoke('recording-auto-start'),
  recordingClipSave: (payload) => ipcRenderer.invoke('recording-clip-save', payload),
  recordingMarkerAdd: (payload) => ipcRenderer.invoke('recording-marker-add', payload),
  recordingMarkersList: (payload) => ipcRenderer.invoke('recording-markers-list', payload),
  recordingClipsList: () => ipcRenderer.invoke('recording-clips-list'),
  recordingStorageInfo: () => ipcRenderer.invoke('recording-storage-info'),
  recordingCaptureTargets: (refresh = false) => ipcRenderer.invoke('recording-capture-targets', refresh === true),
  recordingProcessesList: () => ipcRenderer.invoke('recording-processes-list'),
  recordingChooseFolder: () => ipcRenderer.invoke('recording-choose-folder'),
  recordingOpenFolder: () => ipcRenderer.invoke('recording-open-folder'),
  recordingClipUrl: (id) => ipcRenderer.invoke('recording-clip-url', id),
  recordingClipCopy: (id) => ipcRenderer.invoke('recording-clip-copy', id),
  recordingClipDelete: (id) => ipcRenderer.invoke('recording-clip-delete', id),
  recordingEditorStart: (payload) => ipcRenderer.invoke('recording-editor-start', payload),
  recordingEditorAudio: (sourceId) => ipcRenderer.invoke('recording-editor-audio', sourceId),
  recordingEditorStatus: (jobId) => ipcRenderer.invoke('recording-editor-status', jobId),
  recordingEditorCancel: (jobId) => ipcRenderer.invoke('recording-editor-cancel', jobId),
  recordingEditorOpen: (jobId) => ipcRenderer.invoke('recording-editor-open', jobId),
  recordingEditorShare: (jobId) => ipcRenderer.invoke('recording-editor-share', jobId),
  recordingEditorCopy: (jobId) => ipcRenderer.invoke('recording-editor-copy', jobId),
  recordingEditorFolder: (jobId) => ipcRenderer.invoke('recording-editor-folder', jobId),
  // M2D: mock-only featureset control. The channels exist ONLY in mock mode
  // (real mode rejects with "No handler registered" - the renderer never
  // calls them there: the dropdown renders only when health.backend === 'mock').
  mockListFeaturesets: () => ipcRenderer.invoke('mock:list-featuresets'),
  mockSetFeatureset: (id) => ipcRenderer.invoke('mock:set-featureset', id),
  // M4-D2: mock-only boot-apply flow probe (the REAL window-path boot apply
  // in mock mode; the log records what it did). Mock mode only.
  mockRunBootApply: () => ipcRenderer.invoke('mock:run-boot-apply'),
  mockBootApplyLog: () => ipcRenderer.invoke('mock:boot-apply-log'),
  // M31 selection IPC: requests terminate at the main renderer; updates
  // are delivered atomically to both renderer windows.
  onDeviceSelectionRequested: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('device-selection:request', listener);
    return () => ipcRenderer.removeListener('device-selection:request', listener);
  },
  onDeviceSelectionUpdated: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('device-selection:updated', listener);
    return () => ipcRenderer.removeListener('device-selection:updated', listener);
  },
  onOcModeUpdated: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('oc-mode:updated', listener);
    return () => ipcRenderer.removeListener('oc-mode:updated', listener);
  },
  onTelemetrySample: (cb) => {
    const listener = (_event, sample) => cb(sample);
    ipcRenderer.on('telemetry:sample', listener);
    return () => ipcRenderer.removeListener('telemetry:sample', listener);
  },
  onIntelDriverDownloadProgress: (cb) => {
    const listener = (_event, progress) => cb(progress);
    ipcRenderer.on('intel-driver-download:progress', listener);
    return () => ipcRenderer.removeListener('intel-driver-download:progress', listener);
  },
  onUpdateDownloadProgress: (cb) => {
    const listener = (_event, progress) => cb(progress);
    ipcRenderer.on('update:download-progress', listener);
    return () => ipcRenderer.removeListener('update:download-progress', listener);
  },
  // M4-D: pushed window-maximize state (the title-bar max button icon
  // follows the live state; main sends on maximize/unmaximize).
  onWindowMaximizedChanged: (cb) => {
    const listener = (_event, state) => cb(state);
    ipcRenderer.on('window:maximized-changed', listener);
    return () => ipcRenderer.removeListener('window:maximized-changed', listener);
  },
  onStabilityStatus: (cb) => {
    const listener = (_event, status) => cb(status);
    ipcRenderer.on('stability:status', listener);
    return () => ipcRenderer.removeListener('stability:status', listener);
  },
  onRecordingStateUpdated: (cb) => {
    const listener = (_event, state) => cb(state);
    ipcRenderer.on('recording:state', listener);
    return () => ipcRenderer.removeListener('recording:state', listener);
  },
  onRecordingSettingsUpdated: (cb) => {
    const listener = (_event, settings) => cb(settings);
    ipcRenderer.on('recording:settings', listener);
    return () => ipcRenderer.removeListener('recording:settings', listener);
  },
  onRecordingPillSettingsUpdated: (cb) => {
    const listener = (_event, settings) => cb(settings);
    ipcRenderer.on('recording:pill-settings', listener);
    return () => ipcRenderer.removeListener('recording:pill-settings', listener);
  },
  onRecordingActionResult: (cb) => {
    const listener = (_event, result) => cb(result);
    ipcRenderer.on('recording:action', listener);
    return () => ipcRenderer.removeListener('recording:action', listener);
  },
  onRecordingNotification: (cb) => {
    const listener = (_event, notification) => cb(notification);
    ipcRenderer.on('recording:notification', listener);
    return () => ipcRenderer.removeListener('recording:notification', listener);
  },
  // M16-F1: pushed POST-APPLY device read-backs ({ deviceId, state } on
  // 'device:state-updated') - the tray "Apply active profile" runs entirely
  // in main, so main pushes the fresh read-back; the renderer refreshes its
  // store `state` slot (the dashboard OC status row derives from the live
  // read-back and must flip after a tray apply).
  onStateUpdated: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('device:state-updated', listener);
    return () => ipcRenderer.removeListener('device:state-updated', listener);
  },
  // M24 (Part B): pushed POST-APPLY GRAPHICS read-backs ({ deviceId,
  // graphicsState } on 'graphics:state-updated') - the onStateUpdated twin
  // for the graphics surface: a panel/external graphics apply pushes the
  // fresh read-back, and the main window's Graphics page + the panel's
  // Graphics tab re-render from it in place (the cross-window sync).
  onGraphicsStateUpdated: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('graphics:state-updated', listener);
    return () => ipcRenderer.removeListener('graphics:state-updated', listener);
  },
  // M5: the software overlay (the Overlay window's surface - the main
  // window never calls these; the channels validate in ipc-core.js).
  // onOverlaySettings receives the pushed 'overlay:settings' payload (the
  // scale source of truth - sent by main on every apply, incl. the initial
  // did-finish-load push); overlayGetState/overlayToggle drive the
  // Settings Overlay card.
  onOverlaySettings: (cb) => {
    const listener = (_event, settings) => cb(settings);
    ipcRenderer.on('overlay:settings', listener);
    return () => ipcRenderer.removeListener('overlay:settings', listener);
  },
  overlayGetState: () => ipcRenderer.invoke('overlay:get-state'),
  overlayToggle: () => ipcRenderer.invoke('overlay:toggle'),
  monitorsList: () => ipcRenderer.invoke('monitors:list'),
  overlayMonitorsGet: () => ipcRenderer.invoke('overlay-monitors:get'),
  overlayMonitorsSet: (selection) => ipcRenderer.invoke('overlay-monitors:set', selection),
  // M23: the ADVANCED overlay (the M5 triad, new names - the
  // AMD-Adrenaline-style interactive side panel). onAdvancedOverlaySettings
  // receives the pushed 'advanced-overlay:settings' payload (carrying
  // { position, enabled, hotkeyLetter } - sent by main on every apply,
  // incl. the initial did-finish-load push); advancedOverlayGetState/
  // advancedOverlayToggle drive the Overlay view's Advanced card.
  onAdvancedOverlaySettings: (cb) => {
    const listener = (_event, settings) => cb(settings);
    ipcRenderer.on('advanced-overlay:settings', listener);
    return () => ipcRenderer.removeListener('advanced-overlay:settings', listener);
  },
  // Host-emitted notice that a WebView2 process (GPU/renderer) died and the
  // view was rebuilt. Carries { reason, kind, process, recovery } so the UI can
  // explain why the tuning panel closed instead of showing a silent blank page.
  onRenderProcessRestarted: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('render-process-restarted', listener);
    return () => ipcRenderer.removeListener('render-process-restarted', listener);
  },
  // Host-emitted notice that a WebView2 process (GPU/renderer) failed while the
  // view survives. The host records the event against any active Stability run
  // before sending this, so the UI can explain a failed window.
  onRenderProcessFailed: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('render-process-gone', listener);
    return () => ipcRenderer.removeListener('render-process-gone', listener);
  },
  advancedOverlayGetState: () => ipcRenderer.invoke('advanced-overlay:get-state'),
  advancedOverlayToggle: () => ipcRenderer.invoke('advanced-overlay:toggle'),
  // M23: the panel's custom close button - the DEDICATED
  // 'advanced-overlay:close' channel (a SESSION hide; the main window is
  // never closed by the panel).
  advancedOverlayClose: () => ipcRenderer.invoke('advanced-overlay:close'),
  // Custom-drawn tray context menu (native host only). The host creates a
  // hidden tray-menu WebView and pushes its content/geometry; the renderer
  // acknowledges with 'shown' only after it has painted, so the menu never
  // flashes stale rows. Every operation is role-authorized in the host.
  onTrayMenuOpen: (cb) => {
    const listener = (_event, payload) => cb(payload);
    ipcRenderer.on('tray-menu:open', listener);
    return () => ipcRenderer.removeListener('tray-menu:open', listener);
  },
  trayMenuCommand: (command) => ipcRenderer.invoke('tray-menu-command', command),
  // M25: auto-update IPC (GitHub Releases check/download/install).
  updateCheck: (intent = 'startup') => ipcRenderer.invoke('update:check', { intent }),
  changelogLatest: (version) => version === undefined
    ? ipcRenderer.invoke('changelog:latest')
    : ipcRenderer.invoke('changelog:latest', version),
  updateDownload: (assetUrl) => ipcRenderer.invoke('update:download', assetUrl),
  updateInstall: (token) => ipcRenderer.invoke('update:install', token),
});
