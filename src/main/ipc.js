// Arc Power - IPC registration over ipcMain. The whitelisted channel set and
// all handler logic live in ipc-core.js (electron-free, unit-testable); this
// module only binds the map to ipcMain.handle.

import { app, ipcMain, powerMonitor } from 'electron';
import { createIpcHandlers, assertNoPayload, DEVICE_STATE_UPDATED_CHANNEL, GRAPHICS_STATE_UPDATED_CHANNEL, RECORDING_STATE_CHANNEL, RECORDING_SETTINGS_CHANNEL, RECORDING_PILL_SETTINGS_CHANNEL, pushRecordingActionResult, pushRecordingState, DEVICE_SELECTION_UPDATED_CHANNEL, DEVICE_SELECTION_REQUEST_CHANNEL, OC_MODE_UPDATED_CHANNEL, POSTPROCESS_SHARPENING_STATUS_CHANNEL } from './ipc-core.js';
import { createDriverInfo } from './driver-info.js';
import { createRegistryCatalog, REGISTRY_CATALOG } from './registry-catalog.js';
import { createRegistryApply } from './registry-apply.js';
import { createDxgiFpsAdapter } from './fps-dxgi.js';
import { createSysStats } from './sys-stats.js';
import { createMonitorLog } from './monitor-log.js';
import { isElevated as isElevatedReal } from './elevation.js';
import { createGameTuningController } from './game-tuning.js';
import { createRtssStartup } from './rtss-startup.js';
import { createIntelDriverDownloadService } from './intel-driver-download.js';
import { createIntelDriverUpdateService } from './intel-driver-update.js';
import { createArcSleepController } from './arc-sleep-controller.js';
import { createArcSleepIGCLLimiter } from './arc-sleep-igcl-limiter.js';
import { createFanResumeController } from './fan-resume-controller.js';
import { createFanResumeStore } from './store/fan-resume-store.js';
import { NativeFanResumeStore } from './store/tauri-native-fan-resume-store.js';
import { withBrokerApplyTransaction } from './apply-lock.js';
import {
  createNativeTemperatureApplyLease,
  NATIVE_TEMPERATURE_APPLY_LEASE_BEGIN,
  NATIVE_TEMPERATURE_APPLY_LEASE_FINISH,
  NATIVE_TEMPERATURE_APPLY_LEASE_CANCEL,
} from './native-temperature-apply-lease.js';
import path from 'node:path';
import { isAuthorizedRestrictedRendererIpc, isRestrictedRendererIpcChannel } from './restricted-renderer-ipc.js';

/**
 * Register every whitelisted handler on ipcMain. Returns a teardown that
 * stops all telemetry services (call on app quit).
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   getWindow: () => import('electron').BrowserWindow,
 *   startup?: import('./startup.js').RunKeyStartup,
 *   rtssStartup?: import('./rtss-startup.js').RtssStartup,
 *   driverInfo?: ReturnType<typeof createDriverInfo>,
 *   sysinfo?: { get: () => Promise<unknown> },  // M4-D
 *   windowOps?: {                              // M4-D: BrowserWindow ops
 *     minimize: () => Promise<unknown>,
 *     maximizeToggle: () => Promise<unknown>,
 *     close: () => Promise<unknown>,
 *   },
 *   openExternal?: (url: string) => Promise<unknown>,  // M4-H: shell.openExternal (sidebar GitHub link)
 *   registryCatalog?: ReturnType<typeof createRegistryCatalog>,
 *   registryApply?: ReturnType<typeof createRegistryApply>,
 *   fpsAdapter?: { poll: (deviceId: number) => Promise<unknown>, stop?: () => Promise<void> },
 *   fpsLane?: { poll: (deviceId: number) => Promise<unknown>, stop?: () => Promise<void> } | null,  // Native RTSS foreground-process lane (main.js wires the real lane in the product path)
 *   rtssOverlay?: { publish: (payload: object) => Promise<unknown>|unknown, updateSettings?: (settings: object) => Promise<unknown>|unknown, setKnownDeviceKeys?: (keys: string[], order?: string[], groups?: string[][]) => unknown, clear?: () => Promise<unknown>|unknown, stop?: () => Promise<void> } | null,  // Native RTSS telemetry OSD publisher
 *   rtssFrameLimiter?: { getFrameLimit?: (options?: object) => Promise<object>, applyFrameLimit?: (options?: object) => Promise<object> } | null,  // Native RTSS profile limiter; IGCL remains the fallback
 *   foregroundApi?: { detect: () => Promise<string | null> },  // M10a: the foreground-window Graphics-API detector (the real koffi probe; the DEFAULT is the null-returning detector - mock/ui-verify never run it)
 *   memoryUtil?: { detect: () => Promise<number | null> },  // M12/M14: the RAM detector (GlobalMemoryStatusEx -> the USED RAM in BYTES - total - avail; the real koffi probe; the DEFAULT is the null-returning detector - mock/ui-verify never run it)
 *   sysStats?: { sample: () => Promise<{ cpuUtilPct: number | null, cpuTempC: number | null, cpuFreqMhz: number | null, gpuMemUsedBytes: number | null }>, sampleFast?: () => Promise<object>, sampleSlow?: () => Promise<object>, startSlowLane?: (cadenceMs?: number) => void, stopSlowLane?: () => void } | { current: object | null },  // M4-D2: CPU/GPU system stats (OS-formatted counters, single-sample). M17g: the telemetry push samples the FAST lane (sampleFast) per tick - never the slow PowerShell query; the slow lane runs on the adapter's own background timer (startSlowLane/stopSlowLane, tied to the telemetry session lifecycle). M17p: main.js may pass a MUTABLE HOLDER ({ current: null } - the sysStats block lands AFTER registerIpc; createIpcHandlers' ONE normalize unwraps it per-access; a plain adapter passes through).
 *   monitorLog?: { append: (sample: object) => Promise<unknown> },
 *   appLifecycle?: { clearCacheAndRestart: () => Promise<{ ok: boolean, restarting: boolean }> },  // M52: injected restart seam
 *   rebuildTray?: () => Promise<unknown>,
 *   oldIgcl?: object,
 *   applyRunner?: object | null,
 *   isElevated?: () => boolean,
 *   buildKind?: 'installed' | 'portable' | 'dev',  // M4-E: app:build-info
 *   buildCommit?: string,  // About-row build commit (app-version payload); main.js injects it (mock = fixture), default 'unknown'
 *   portableWrapperPath?: string | null,  // M98: validated portable wrapper target shared by classification and replacement
 *   startupUpdateCheck?: (options: { buildKind: string, intent: 'startup' | 'manual' }) => Promise<object>,
 *   bootApplyOutcome?: () => ({ ok: boolean, detail: string, at: number } | null),  // M4N: the window-path boot apply's outcome record (main.js; null when no boot apply ran)
 *   mock?: { listFeaturesets: () => Promise<unknown>, setFeatureset: (id: string) => Promise<unknown>, runBootApply?: () => Promise<unknown>, bootApplyLog?: () => Promise<unknown> } | null,
 *   getOverlayWindow?: () => import('electron').BrowserWindow | null,  // M5: the overlay window (null when absent - the emit null-guards it)
 *   overlayOps?: { getState: () => Promise<unknown>, toggle: () => Promise<unknown> },  // M5: the overlay-window ops (main.js wires the real handle)
 *   onOverlaySettings?: (patch: object) => Promise<unknown>,  // M5: the overlay settings reaction (profiles-settings-save)
 *   getAdvancedOverlayWindow?: () => import('electron').BrowserWindow | null,  // M23: the ADVANCED overlay window (the telemetry push's THIRD consumer; null when absent - the emit null-guards it)
 *   advancedOverlayOps?: { getState: () => Promise<unknown>, toggle: () => Promise<unknown> },  // M23: the advanced-overlay-window ops (main.js wires the real panel handle)
 *   advancedOverlayClose?: () => Promise<unknown>,  // M23: the panel's custom close op (the dedicated 'advanced-overlay-close' channel)
 *   onAdvancedOverlaySettings?: (patch: object) => Promise<unknown>,  // M23: the advanced-overlay settings reaction (profiles-settings-save)
 *   sysmanPowerLimits?: object | null,  // M17f: the sysman power-limits consumer (the PL2 companion + the 'power-limits:read' source)
 *   gameProfiles?: object,  // D2: injected atomic per-game sidecar store
 *   gameScan?: { scan: () => Promise<{ apps: object[], error?: string }> },  // D2: read-only running-process scanner
 *   chooseGameExecutable?: () => Promise<string|null|{ canceled?: boolean, filePaths?: string[] }>,
 *   gameArtwork?: (exePath: string) => Promise<string|null|{ artwork?: string|null, banner?: string|null }>,
 *   recordingStore?: import('./store/recording-store.js').RecordingStore,
 *   recordingCopyFile?: (filePath: string) => Promise<boolean>,
 *   recordingEngine?: { getState: () => object, probe: () => Promise<object>, startRecording: (settings: object) => Promise<object>, startReplay: (settings: object) => Promise<object>, stop: () => Promise<object>, saveReplayClip: (request: object) => Promise<object>, shutdownIfIdle?: () => Promise<object>, shutdown: () => Promise<object>, subscribe?: (cb: (state: object) => void) => () => void },
 *   recordingRuntimeAcquire?: (event?: object) => Promise<object>|object,
 *   recordingRuntimeRelease?: (event?: object) => Promise<object>|object,
 *   recordingRuntimeShutdownIfIdle?: () => Promise<object>|object,
 *   chooseRecordingDirectory?: () => Promise<string|null>,
 *   openRecordingFolder?: (directory: string) => Promise<unknown>,
 *   recordingCaptureTargets?: (refresh?: boolean) => Promise<{ displays: object[], windows: object[] }>,
 *   refreshRecordingHotkeys?: () => Promise<unknown>,
 *   getRecordingHotkeyState?: () => object,
 *   onRecordingActionResult?: (result: object) => void,
 *   onRecordingState?: (state: object, previous: object | null) => void,
 *   getRecordingMemorySavingMode?: () => boolean,
 *   recordingEditor?: object,
 *   stabilityLab?: object,
 *   stabilityStore?: object,
 *   stabilityWorkload?: object,
 *   wheaMonitor?: object,
 *   overlayLayoutStore?: object,
 *   obsStream?: object,
 *   applyOverlayLayout?: (layout: object) => Promise<void>|void,
 * }} ctx
 * @returns {() => Promise<void>}
 */
export function registerIpc({ backend, store, getWindow, startup = createStartup(), rtssStartup = createRtssStartup(), driverInfo = createDriverInfo(), driverMonitor = null, sysinfo, windowOps, openExternal = async () => {}, registryCatalog = createRegistryCatalog(), registryApply = createRegistryApply(REGISTRY_CATALOG, { isElevated: isElevatedReal }), fpsAdapter = createDxgiFpsAdapter(), fpsLane = null, rtssOverlay = null, rtssFrameLimiter = null, foregroundApi = { detect: async () => null }, memoryUtil = { detect: async () => null }, sysStats = createSysStats(), monitorLog = createMonitorLog({ getDocumentsDir: () => app.getPath('documents') }), appLifecycle = { clearCacheAndRestart: async () => ({ ok: false, restarting: false }) }, rebuildTray = async () => {}, oldIgcl, applyRunner = null, isElevated, buildKind = 'dev', buildCommit = 'unknown', portableWrapperPath = null, startupUpdateCheck = null, bootApplyOutcome = () => null, mock = null, getOverlayWindow = () => null, overlayOps = { getState: async () => ({ exists: false, visible: false, bounds: null, position: 'top-left', scale: 1, enabled: false, hotkeyRegistered: false }), toggle: async () => {} }, onOverlaySettings = async () => {}, getAdvancedOverlayWindow = () => null, advancedOverlayOps = { getState: async () => ({ exists: false, visible: false, position: 'right', scale: 1, enabled: false, hotkeyRegistered: false }), toggle: async () => {} }, advancedOverlayClose = async () => {}, onAdvancedOverlaySettings = async () => {}, sysmanPowerLimits = null, gameProfiles = null, gameScan = null, chooseGameExecutable = async () => null, gameArtwork = async () => null, recordingStore = null, recordingCopyFile = async () => false, recordingEngine = null, recordingLifecycle = null, recordingEditor = null, stabilityLab = null, stabilityStore = null, stabilityWorkload = null, overlayLayoutStore = null, obsStream = null, applyOverlayLayout = async () => {}, chooseRecordingDirectory = async () => null, openRecordingFolder = async () => {}, refreshRecordingHotkeys = async () => null, getRecordingHotkeyState = () => ({ registered: {}, conflicts: {}, error: null }), recordingCaptureTargets = null, onRecordingActionResult = () => {}, onRecordingState = () => {}, getRecordingMemorySavingMode = () => false, nativeTelemetry = false, nativeFanResume = false, nativeArcSleep = false }) {
  let maintenancePending = false;
  const pendingIpcRequests = new Set();
  const waitForPendingRequests = async ({ timeoutMs = 15_000 } = {}) => {
    const pending = [...pendingIpcRequests];
    if (!pending.length) return;
    let timer;
    try {
      await Promise.race([
        Promise.allSettled(pending),
        new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('existing Arc Power requests did not finish before maintenance')), timeoutMs); }),
      ]);
    } finally { clearTimeout(timer); }
  };
  const appLifecycleForHandlers = {
    ...appLifecycle,
    maintenanceAndRestart: typeof appLifecycle.maintenanceAndRestart === 'function'
      ? (action) => appLifecycle.maintenanceAndRestart(action, { waitForPendingRequests })
      : undefined,
  };
  // Mock/UI verification still exercises the production Arc Sleep controller
  // and adapter. Its executor writes only to the in-memory MockBackend; real
  // sessions continue to require the isolated graphics worker.
  const arcSleepApplyRunner = applyRunner ?? (mock ? {
    async graphicsApplyIsolated({ deviceId, settings }) {
      return backend.setGraphicsSettings(deviceId, settings);
    },
  } : null);
  const arcSleepIGCLLimiter = createArcSleepIGCLLimiter({
    backend,
    store,
    applyRunner: arcSleepApplyRunner,
    isElevated: typeof isElevated === 'function' ? isElevated : isElevatedReal,
  });
  const arcSleepController = createArcSleepController({
    store,
    rtssFrameLimiter,
    igclFrameLimiter: arcSleepIGCLLimiter,
    getIdleSeconds: () => {
      try { return powerMonitor.getSystemIdleTime(); } catch { return null; }
    },
    getLoadSignals: async () => {
      const stats = sysStats && typeof sysStats === 'object' && 'current' in sysStats
        ? sysStats.current
        : sysStats;
      return typeof stats?.sampleArcSleepSignals === 'function'
        ? stats.sampleArcSleepSignals()
        : null;
    },
    acquireAdaptiveSampler: () => {
      const stats = sysStats && typeof sysStats === 'object' && 'current' in sysStats
        ? sysStats.current
        : sysStats;
      return stats?.acquireArcSleepGpuSampler?.() ?? null;
    },
    getObservedFps: async () => {
      if (typeof fpsLane?.pollForArcSleep !== 'function') return { eligible: false, reason: 'rtss-unavailable' };
      const observation = await fpsLane.pollForArcSleep();
      if (!observation) return { eligible: false, reason: 'rtss-unavailable' };
      const stats = sysStats && typeof sysStats === 'object' && 'current' in sysStats
        ? sysStats.current
        : sysStats;
      if (typeof stats?.isArcSleepProcessOnActiveGpu !== 'function') {
        return { ...observation, eligible: false, reason: 'selected-gpu-unconfirmed' };
      }
      const eligible = await stats.isArcSleepProcessOnActiveGpu(observation.processId);
      return eligible
        ? { ...observation, eligible: true }
        : { ...observation, eligible: false, reason: 'selected-gpu-unconfirmed' };
    },
  });
  const wheaMonitor = arguments[0]?.wheaMonitor ?? null;
  const intelDriverUpdateService = arguments[0]?.intelDriverUpdateService ?? createIntelDriverUpdateService();
  const intelDriverDownloadService = arguments[0]?.intelDriverDownloadService
    ?? createIntelDriverDownloadService({ appDataPath: app.getPath('appData'), appApi: app, intelDriverUpdateService });
  const recordingRuntimeAcquire = arguments[0]?.recordingRuntimeAcquire
    ?? (async () => recordingEngine?.getState?.() ?? null);
  const recordingRuntimeRelease = arguments[0]?.recordingRuntimeRelease
    ?? (async () => recordingEngine?.getState?.() ?? null);
  const recordingRuntimeShutdownIfIdle = arguments[0]?.recordingRuntimeShutdownIfIdle
    ?? (async () => recordingEngine?.shutdownIfIdle?.() ?? null);
  const postprocessSharpening = arguments[0]?.postprocessSharpening ?? null;
  // Single owner: when the elevated native host installed its Arc Sleep
  // controller it owns the limiter, the recovery journal and the Base Cap.
  // Electron still keeps the controller object for read-shaped answers, but the
  // transaction seam is withheld - otherwise `profiles-settings-save` (ipc-core's
  // `arcSleep` branch), the delegated graphics paths and `game-settings-save`
  // would run `initialize()`/`setSettings()` here and write the same limiter and
  // journal outside the native controller's lock. Every handler in this module
  // must use this handle, never the raw controller.
  const arcSleepSeam = nativeArcSleep ? {
    getSnapshot: (...args) => (typeof arcSleepController.getSnapshot === 'function'
      ? arcSleepController.getSnapshot(...args)
      : null),
  } : arcSleepController;
  const { handlers, stopAllTelemetry } = createIpcHandlers({
    backend,
    store,
    startup,
    rtssStartup,
    driverInfo,
    intelDriverUpdateService,
    intelDriverDownloadService,
    driverMonitor,
    sysinfo,
    windowOps,
    openExternal,
    registryCatalog,
    registryApply,
    fpsAdapter,
    fpsLane,
    rtssOverlay,
    nativeTelemetry: arguments[0]?.nativeTelemetry === true,
    rtssFrameLimiter,
    arcSleepController: arcSleepSeam,
    foregroundApi,
    memoryUtil,
    sysStats,
    onSysStatsReady: () => arcSleepSeam.onAdaptiveSamplerReady?.(),
    appLifecycle: appLifecycleForHandlers,
    monitorLog,
    rebuildTray,
    appVersion: app.getVersion(),
    buildCommit,
    buildKind,
    portableWrapperPath,
    startupUpdateCheck,
    bootApplyOutcome,
    oldIgcl,
    applyRunner,
    isElevated,
    mock,
    getOverlayWindow,
    overlayOps,
    onOverlaySettings,
    advancedOverlayOps,
    advancedOverlayClose,
    onAdvancedOverlaySettings,
    onRecordingMemorySavingSettings: arguments[0]?.onRecordingMemorySavingSettings,
    getRecordingMemorySavingMode,
    sysmanPowerLimits,
    gameProfiles,
    postprocessSharpening,
    onPostprocessScaleHotkeySettings: arguments[0]?.onPostprocessScaleHotkeySettings,
    getPostprocessScaleHotkeyState: arguments[0]?.getPostprocessScaleHotkeyState,
    gameScan: gameScan ?? undefined,
    chooseGameExecutable,
    gameArtwork,
    recordingStore,
    recordingCopyFile,
    recordingEngine,
    recordingRuntimeAcquire,
    recordingRuntimeRelease,
    recordingRuntimeShutdownIfIdle,
    recordingLifecycle,
    recordingEditor,
    stabilityLab,
    stabilityStore,
    stabilityWorkload,
    wheaMonitor,
    overlayLayoutStore,
    obsStream,
    applyOverlayLayout,
    chooseRecordingDirectory,
    openRecordingFolder,
    refreshRecordingHotkeys,
    getRecordingHotkeyState,
    recordingCaptureTargets,
    emit: (channel, payload) => {
      // Push-style selection request goes only to the main renderer. The
      // panel never receives its own request and cannot recurse through the
      // device-set persistence channel.
      if (channel === DEVICE_SELECTION_REQUEST_CHANNEL) {
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
        return;
      }
      if (channel === DEVICE_SELECTION_UPDATED_CHANNEL) {
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
        const overlayWin = getOverlayWindow();
        if (overlayWin && !overlayWin.isDestroyed()) overlayWin.webContents.send(channel, payload);
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(channel, payload);
        return;
      }
      // Only push-style channels cross the window boundary; request/response
      // channels return their payload via the invoke promise.
      if (channel === 'stability:status') {
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
        return;
      }
      if (channel === 'intel-driver-download:progress') {
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
        return;
      }
      if (channel === 'update:download-progress') {
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
        return;
      }
      if (channel !== 'telemetry:sample') return;
      const win = getWindow();
      if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
      // M5: the telemetry push forwards to the OVERLAY window too (its
      // stat lines + frametime series live off the same sample stream).
      // NULL-GUARDED: the overlay may not exist yet when the first sample
      // arrives (and never exists in headless/apply modes).
      const overlayWin = getOverlayWindow();
      if (overlayWin && !overlayWin.isDestroyed()) overlayWin.webContents.send(channel, payload);
      // M23: the telemetry push forwards to the ADVANCED overlay window as
      // the THIRD consumer (the panel's live clock/temp/fan/power readout
      // strip rides the same sample stream). NULL-GUARDED like the HUD.
      const advancedOverlayWin = getAdvancedOverlayWindow();
      if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(channel, payload);
    },
  });
  const rawApplySettings = handlers['apply-settings'];
  const tauriTransport = arguments[0]?.tauriTransport;
  const nativeTemperatureApplyLease = tauriTransport?.registerPrivate && !mock
    ? createNativeTemperatureApplyLease({
      backend,
      isElevated: typeof isElevated === 'function' ? isElevated : isElevatedReal,
      mockMode: Boolean(mock),
      withTransaction: withBrokerApplyTransaction,
    })
    : null;
  if (nativeTemperatureApplyLease) {
    tauriTransport.registerPrivate(NATIVE_TEMPERATURE_APPLY_LEASE_BEGIN,
      (payload) => nativeTemperatureApplyLease.begin(payload),
      { onClose: (reason) => nativeTemperatureApplyLease.close(reason) });
    tauriTransport.registerPrivate(NATIVE_TEMPERATURE_APPLY_LEASE_FINISH,
      (payload) => nativeTemperatureApplyLease.finish(payload));
    tauriTransport.registerPrivate(NATIVE_TEMPERATURE_APPLY_LEASE_CANCEL,
      (payload) => nativeTemperatureApplyLease.cancel(payload));
  }
  const fanResumeStore = arguments[0]?.fanResumeStore
    ?? (tauriTransport
      ? new NativeFanResumeStore({
          dir: store?.dir ?? path.join(app.getPath('appData'), 'ArcPower'),
          request: (...args) => tauriTransport.requestNativeStore(...args),
        })
      : createFanResumeStore({ dir: store?.dir ?? path.join(app.getPath('appData'), 'ArcPower') }));
  const fanResumeController = createFanResumeController({
    backend, store: fanResumeStore, rawApplySettings,
    isElevated: typeof isElevated === 'function' ? isElevated : isElevatedReal,
    applyRunner,
    onStatus: () => {
      const target = getWindow();
      if (target && !target.isDestroyed()) target.webContents.send('fan-resume:status');
    },
    onState: ({ deviceId, state }) => {
      const payload = { deviceId, state };
      for (const target of [getWindow(), getAdvancedOverlayWindow?.()]) {
        if (target && !target.isDestroyed()) target.webContents.send(DEVICE_STATE_UPDATED_CHANNEL, payload);
      }
    },
  });
  handlers['apply-settings'] = (...args) => fanResumeController.runUserApply(args);
  handlers['fan-resume:get'] = async (payload) => {
    if (!payload || !Number.isInteger(payload.deviceId) || typeof payload.deviceKey !== 'string' || !payload.deviceKey.trim()) throw new Error('fan-resume:get requires the selected GPU identity');
    return fanResumeController.getState(payload.deviceId, payload.deviceKey);
  };
  handlers['fan-resume:set'] = async (payload) => fanResumeController.setEnabled(payload);
  if (tauriTransport && !nativeFanResume) {
    tauriTransport.setPowerHandler?.((payload) => {
      if (payload?.state === 'resume') void fanResumeController.onResume();
      else if (payload?.state === 'suspend') fanResumeController.onSuspend();
    });
  }
  void fanResumeController.initialize().catch(() => {});
  const recordingStateWithSettings = (state) => state && typeof state === 'object'
    ? { ...state, memorySavingMode: getRecordingMemorySavingMode() === true }
    : state;
  let previousRecordingState = recordingStateWithSettings(recordingEngine?.getState?.() ?? null);
  const unsubscribeRecordingState = recordingEngine?.subscribe?.((state) => {
    const enrichedState = recordingStateWithSettings(state);
    pushRecordingState({ getWindow, state: enrichedState, getHotkeyState: getRecordingHotkeyState });
    // The Advanced Overlay has its own renderer and therefore does not see
    // the main window's recording-state push. Forward the same normalized
    // envelope so its Record/Instant Replay quick actions stay live when a
    // global hotkey or the main Recording page changes the engine.
    const advancedOverlayWin = getAdvancedOverlayWindow();
    if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) {
      advancedOverlayWin.webContents.send(RECORDING_STATE_CHANNEL, { ...enrichedState, hotkeys: getRecordingHotkeyState() });
    }
    try { onRecordingState(enrichedState, previousRecordingState); } catch { /* desktop notifications are best effort */ }
    previousRecordingState = enrichedState;
  });
  const unsubscribePostprocessSharpeningStatus = postprocessSharpening?.subscribeStatus?.((status) => {
    const win = getWindow();
    if (win && !win.isDestroyed()) win.webContents.send(POSTPROCESS_SHARPENING_STATUS_CHANNEL, status);
  });
  // The foreground detector is absent in mock/ui-verify mode. In the real
  // product it gives Game Profiles the same executable identity used by the
  // overlay, while the controller keeps the launch/exit lifecycle in one
  // serialized main-process loop.
  const gameTuning = foregroundApi?.detectProcess && gameProfiles?.loadCatalog
    ? createGameTuningController({
        foregroundApi,
        gameProfiles,
        store,
        listDevices: () => backend.listDevices(),
        applyProfile: (deviceId, settings) => handlers['apply-settings'](deviceId, settings, { profileApply: true }),
        readCurrent: (deviceId) => handlers['get-current-settings'](deviceId),
      })
    : null;
  gameTuning?.start();
  const recordingInvokeActions = {
    'recording-start': { action: 'start', requestedMode: 'video' },
    'recording-replay-start': { action: 'start', requestedMode: 'replay' },
    'recording-stop': { action: 'stop' },
    'recording-clip-save': { action: 'saveClip' },
  };
  const recordingSaveLifecycle = (result) => {
    if (!result || typeof result !== 'object') return result;
    const state = result.state ?? recordingEngine?.getState?.() ?? null;
    return {
      ...result,
      ...(result.instantReplaySave || state?.instantReplaySave
        ? { instantReplaySave: result.instantReplaySave ?? state.instantReplaySave }
        : {}),
    };
  };
  const publishRecordingActionResult = (result) => {
    const enriched = recordingSaveLifecycle(result);
    pushRecordingActionResult({ getWindow, result: enriched });
    try { onRecordingActionResult(enriched); } catch { /* desktop notifications are best effort */ }
  };
  // M3-C-E: serialize OC-mode writes across the main renderer and the
  // Advanced Overlay. Without this, two windows can race their persistence
  // and one window can broadcast a stale capability snapshot after the other
  // has already changed the same physical GPU.
  let ocModeSetQueue = Promise.resolve();
  let nextOcModeRevision = 0;
  let globalSharpeningRevision = 0;
  let globalAsrRevision = 0;
  for (const [channel, fn] of Object.entries(handlers)) {
    const isMaintenanceChannel = channel === 'app:maintenance-restart' || channel === 'app:clear-cache-restart';
    const invokeHandler = async (event, ...args) => {
      if (isRestrictedRendererIpcChannel(channel)) {
        if (!isAuthorizedRestrictedRendererIpc(channel, event, { getWindow, getAdvancedOverlayWindow })) {
          throw new Error(`${channel} is not authorized for this renderer frame`);
        }
      }
      const recordingAction = recordingInvokeActions[channel];
      const previousRecordingState = recordingAction?.action === 'stop' ? recordingEngine?.getState?.() : null;
      let releaseOcModeSet = null;
      let ocModeRevision = null;
      if (channel === 'oc-mode-set') {
        const previousOcModeSet = ocModeSetQueue;
        ocModeSetQueue = new Promise((resolve) => { releaseOcModeSet = resolve; });
        await previousOcModeSet;
      }
      let out;
      try {
        if (isMaintenanceChannel) await fanResumeController.quiesce();
        if (channel === 'recording-runtime-acquire') {
          assertNoPayload(args, channel);
          out = await recordingRuntimeAcquire(event);
        } else if (channel === 'recording-runtime-release') {
          assertNoPayload(args, channel);
          out = await recordingRuntimeRelease(event);
        } else {
          const invoke = () => fn(...args);
          // Game settings can move the same cap Arc Sleep brackets, so they run
          // inside the controller transaction - but only through the shared seam
          // handle, which withholds it when the native host owns Arc Sleep.
          out = (channel === 'game-settings-save' || channel === 'game-settings-delete')
            && typeof arcSleepSeam?.withTransaction === 'function'
            ? await arcSleepSeam.withTransaction(invoke)
            : await invoke();
          if (channel === 'oc-mode-set') ocModeRevision = ++nextOcModeRevision;
        }
      } catch (error) {
        if (releaseOcModeSet) {
          releaseOcModeSet();
          releaseOcModeSet = null;
        }
        if (recordingAction) {
          publishRecordingActionResult({
            action: recordingAction.action,
            ok: false,
            error: error instanceof Error ? error.message : String(error),
            ...(recordingAction.requestedMode ? { requestedMode: recordingAction.requestedMode } : {}),
            ...(previousRecordingState ? { preActionMode: previousRecordingState.mode, didStop: previousRecordingState.running === true } : {}),
            state: recordingEngine?.getState?.() ?? null,
          });
        }
        throw error;
      }
      // Save Instant Replay has no engine state transition, so publish its successful
      // result here. Start/stop success toasts are driven by the global state
      // stream, which covers both buttons and registered hotkeys exactly once.
      if (recordingAction?.action === 'saveClip') {
        publishRecordingActionResult({
          action: 'saveClip',
          ok: true,
          error: null,
          state: recordingEngine?.getState?.() ?? null,
        });
      }
      if (channel === 'postprocess-sharpening:set' || channel === 'arc-super-resolution:set') {
        const kind = channel === 'postprocess-sharpening:set' ? 'sharpening' : 'asr';
        const revision = kind === 'sharpening' ? ++globalSharpeningRevision : ++globalAsrRevision;
        const payload = { kind, revision, state: out };
        for (const target of [getWindow()]) {
          if (target && !target.isDestroyed()) target.webContents.send('postprocess-global-settings:updated', payload);
        }
      }
      // M3-C-E: a Stock/Advanced mode change invalidates the selected
      // adapter's capability ranges. The initiating renderer refreshes its
      // own pair, but the other renderer must receive the same keyed
      // caps/state snapshot or its tuning controls keep stale ranges. This
      // has its own channel: a delayed mode readback must never look like a
      // new device selection and pull the UI back to an older adapter.
      if (channel === 'oc-mode-set') {
        try {
          if (Number.isInteger(args[1]) && out?.ocMode) {
            let caps = null;
            let state = null;
            try {
              const deviceId = args[1];
              [caps, state] = await Promise.all([
                handlers['get-capabilities'](deviceId),
                handlers['get-current-settings'](deviceId),
              ]);
            } catch {
              // Still publish an explicit invalidation below. This matters when a
              // caller rolls back after a successful write whose readback failed:
              // both renderers must stop displaying the old capability ranges.
              caps = null;
              state = null;
            }
            const payload = {
              deviceId: args[1],
              deviceKey: typeof out.deviceKey === 'string' ? out.deviceKey : null,
              ocMode: out.ocMode,
              caps,
              state,
              revision: ocModeRevision,
            };
            for (const target of [getWindow(), getAdvancedOverlayWindow?.()]) {
              if (target && !target.isDestroyed()) target.webContents.send(OC_MODE_UPDATED_CHANNEL, payload);
            }
          }
        } finally {
          // Keep this release outside the integer-device-id branch: legacy
          // global oc-mode-set calls do not broadcast, but they still own the
          // serialized queue and must unblock the next writer.
          if (releaseOcModeSet) {
            releaseOcModeSet();
            releaseOcModeSet = null;
          }
        }
      }
      // Recording settings are shared by the main Recording page and the
      // Advanced Overlay quick-controls. Broadcast the normalized result to
      // both renderer windows after every successful save.
      if (channel === 'recording-settings-save' && out?.settings) {
        const payload = out.settings;
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(RECORDING_SETTINGS_CHANNEL, payload);
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(RECORDING_SETTINGS_CHANNEL, payload);
      }
      // The Recording Pill and desktop-toast preferences are persisted with
      // profile settings rather than the recording profile. Broadcast their
      // normalized values to both renderer surfaces so a profile-settings
      // save cannot leave the Recording page or Advanced Overlay stale.
      if (channel === 'profiles-settings-save' && out
        && (typeof out.overlayRecordingPill === 'boolean' || typeof out.recordingToastsEnabled === 'boolean')) {
        const payload = {
          ...(typeof out.overlayRecordingPill === 'boolean' ? { enabled: out.overlayRecordingPill } : {}),
          ...(typeof out.recordingToastsEnabled === 'boolean' ? { toastsEnabled: out.recordingToastsEnabled } : {}),
        };
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(RECORDING_PILL_SETTINGS_CHANNEL, payload);
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(RECORDING_PILL_SETTINGS_CHANNEL, payload);
      }
      if (channel === 'profiles-settings-save' && out && typeof out.memorySavingMode === 'boolean') {
        const state = recordingStateWithSettings(recordingEngine?.getState?.() ?? null);
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(RECORDING_STATE_CHANNEL, { ...state, hotkeys: getRecordingHotkeyState() });
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(RECORDING_STATE_CHANNEL, { ...state, hotkeys: getRecordingHotkeyState() });
      }
      // M24 (Part B): the cross-window settings sync - an apply/reset from
      // ANY renderer (the main window OR the advanced-overlay panel) pushes
      // the FRESH read-back to BOTH windows, so the other surface re-renders
      // in place (today a panel apply writes the driver but the main window
      // keeps showing the stale value until a full page re-render). Both
      // sends null-guard the windows (the emit pattern); the main window's
      // OWN applies get a redundant push (same state, ocStateChanged false ->
      // no visible change; the app.ts handler already guards the deviceId).
      // The panel's own onStateUpdated re-renders from its push too
      // (bidirectional freshness, free).
      if ((channel === 'apply-settings' || channel === 'reset-to-defaults') && out && out.state != null) {
        const payload = { deviceId: args[0], state: out.state };
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(DEVICE_STATE_UPDATED_CHANNEL, payload);
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(DEVICE_STATE_UPDATED_CHANNEL, payload);
      } else if (channel === 'graphics:apply' && out && out.graphicsState != null) {
        const payload = { deviceId: args[0], graphicsState: out.graphicsState };
        const win = getWindow();
        if (win && !win.isDestroyed()) win.webContents.send(GRAPHICS_STATE_UPDATED_CHANNEL, payload);
        const advancedOverlayWin = getAdvancedOverlayWindow();
        if (advancedOverlayWin && !advancedOverlayWin.isDestroyed()) advancedOverlayWin.webContents.send(GRAPHICS_STATE_UPDATED_CHANNEL, payload);
      }
      return out;
    };
    const registeredHandler = (event, ...args) => {
      if (maintenancePending) throw new Error('Arc Power is preparing a maintenance restart');
      if (isMaintenanceChannel) maintenancePending = true;
      if (isMaintenanceChannel) fanResumeController.setMaintenance(true);
      const request = invokeHandler(event, ...args);
      if (isMaintenanceChannel) {
        return request.then((result) => {
          if (result?.restarting !== true) { maintenancePending = false; fanResumeController.setMaintenance(false); }
          return result;
        }, (error) => {
          maintenancePending = false;
          fanResumeController.setMaintenance(false);
          throw error;
        });
      }
      pendingIpcRequests.add(request);
      void request.finally(() => pendingIpcRequests.delete(request)).catch(() => {});
      return request;
    };
    ipcMain.handle(channel, registeredHandler);
    // The optional native-host adapter reaches the same validation,
    // serialization, leases, controller hooks and post-success broadcasts.
    arguments[0]?.tauriTransport?.register(channel, registeredHandler);
  }
  if (!tauriTransport && !nativeFanResume) {
    powerMonitor.on('resume', fanResumeController.onResume);
    powerMonitor.on('suspend', fanResumeController.onSuspend);
  }
  // Single owner: `nativeArcSleep` is true only when the elevated Tauri host
  // installed its controller. Two started controllers would race over the same
  // RTSS/IGCL cap and recovery journal, so Electron starts its own in every
  // other case: standalone Electron, mock runs, and unelevated Tauri runs where
  // the native limiter writers are unavailable.
  if (!nativeArcSleep) {
    void arcSleepController.start().catch((error) => {
      console.error(`[arc-sleep] startup failed: ${error instanceof Error ? error.message : String(error)}`);
    });
  }
  // The teardown closes the native RTSS mapping and leaves no provider state
  // behind on app exit.
  const stopFps = () => Promise.all([
    fpsAdapter.stop?.().catch(() => {}),
    fpsLane?.stop?.().catch(() => {}),
    Promise.resolve(rtssOverlay?.stop?.()).catch(() => {}),
  ]);
  return async () => {
    nativeTemperatureApplyLease?.close('IPC teardown');
    if (!nativeFanResume) {
      powerMonitor.removeListener('resume', fanResumeController.onResume);
      powerMonitor.removeListener('suspend', fanResumeController.onSuspend);
    }
    unsubscribeRecordingState?.();
    unsubscribePostprocessSharpeningStatus?.();
    await gameTuning?.stop();
    await fanResumeController.stop();
    await arcSleepController.stop();
    await stopAllTelemetry();
    await stopFps();
    await recordingEngine?.shutdown?.();
  };
}
