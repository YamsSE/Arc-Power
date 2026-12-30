// Arc Power - renderer bootstrap: boot sequence (health -> devices -> caps
// -> state -> telemetry), shell render (sidebar + GPU header + page), and
// hash routing.

import { api } from './ipc.ts';
import { bootFocusedDevice, createDeviceSwitcher, stopTelemetry, startTelemetry } from './device.ts';
import { el, svgEl, clear, preserveScrollPositions, resetScrollPositions } from './dom.ts';
import { Store, currentPage, isTelemetryOnlyUpdate, NAV_LABELS, PAGE_IDS } from './router.ts';
import type { Page, PageId } from './router.ts';
import { displayVersion, GpuHeader } from './components/header.ts';
import { driverDownloadIndicator } from './components/driver-download-indicator.ts';
import { setErrorDiagnosticsHandler, toast } from './components/toast.ts';
import { getDriverDownloads, initDriverDownloads, subscribeDriverDownloads } from './driver-downloads.ts';
import { lastVfDiagnostic } from './pure/vf-apply-outcome.ts';
import { headerNeedsRender } from './pure/header-slots.ts';
import { initTitlebar, initUpdaterControl, startupUpdateCheck } from './components/titlebar.ts';
import { promptWaiverAtBoot } from './components/waiver-dialog.ts';
import { openChangelogDialog, isChangelogDialogOpen } from './components/changelog-dialog.ts';
import { decideChangelog, parseStrictVersion, validateReleaseHtmlUrl, PREVIEW_CHANGELOG } from './pure/changelog.ts';
import { dashboardPage } from './pages/dashboard.ts';
import { tuningPage } from './pages/tuning.ts';
import { graphicsPage } from './pages/graphics.ts';
import { arcSleepPage } from './pages/arc-sleep.ts';
import { monitoringPage, redrawMonitoringGraphs } from './pages/monitoring.ts';
import { recordingPage } from './pages/recording.ts';
import { profilesPage } from './pages/profiles.ts';
import { tweaksPage } from './pages/tweaks.ts';
import { settingsPage } from './pages/settings.ts';
import { driverLibraryPage } from './pages/driver-library.ts';
import { rgbPage } from './pages/rgb.ts';
import { rgbStartupDecision } from './pure/rgb-profiles.ts';
import { rgbEffectPlayPayload, rgbZonesPayload } from './pure/rgb-support.ts';
import { getLatestFpsSample, getMonitorLogToFile, filterMonitorLogSample, setMonitorLogMetrics, setMonitorLogToFile, setMonitorLogDir, setLastMonitorLogFile } from './log-state.ts';
import { deviceHardwareKey, resolveBootDevice, resolveFeaturesetSwapSelection } from './pure/device.ts';
import { mergeRebarByStableIdentity } from './pure/rebar-refresh.ts';
import { HIDDEN_TABS_EVENT, isTabHidden, readHiddenTabs } from './pure/hidden-tabs.ts';
import { DEFAULT_THEME, isValidTheme } from './pure/theme.ts';
import { primaryVideoController } from './pure/sysinfo.ts';
import { normalizeBuildCommit } from './pure/build-commit.ts';
import type { RecordingEngineState, TelemetrySample } from './types.ts';
import { closeDropdownMenus } from './components/dropdown.ts';
import { showAutoOcModal } from './components/auto-oc-modal.ts';
import { createRecoveredRetestFlow } from './recovered-retest.ts';
import { createSnowLayer, createSnowToggle } from './components/snow.ts';
import { runNavIntro } from './components/nav-intro.ts';
import { dockCollapseActive, dockCollapseLabel, readDockCollapsed, writeDockCollapsed } from './pure/dock-collapse.ts';
import { navIntroWaiverDelayMs } from './pure/nav-intro.ts';

const PAGES: Record<PageId, Page> = {
  dashboard: dashboardPage,
  tuning: tuningPage,
  // M8: the #/graphics page (the Graphics tab - below Tuning in the
  // sidebar). An unregistered id falls back to the dashboard (S3).
  graphics: graphicsPage,
  'arc-sleep': arcSleepPage,
  monitoring: monitoringPage,
  recording: recordingPage,
  profiles: profilesPage,
  tweaks: tweaksPage,
  'driver-library': driverLibraryPage,
  rgb: rgbPage,
  settings: settingsPage,
};

const store = new Store();

// --- local chrome state (snow, dock collapse, startup intro) ---------------
// The collapsed dock is read at module evaluation (before the first paint), so
// a persisted collapse never flashes open. The classic sidebar ignores the
// class through CSS (see styles.css) while the button stays hidden.
let dockCollapsed = readDockCollapsed();
document.getElementById('app-body')?.classList.toggle('dock-collapsed', dockCollapsed);
let snowLayer: ReturnType<typeof createSnowLayer> | null = null;
const snowToggle = createSnowToggle({
  onChange: (enabled) => { snowLayer?.setEnabled(enabled); },
});
let navIntroRun: ReturnType<typeof runNavIntro> | null = null;

function applyDockCollapseChrome(): void {
  const theme = document.documentElement.dataset.theme ?? DEFAULT_THEME;
  const active = dockCollapseActive(dockCollapsed, theme);
  const button = document.querySelector<HTMLButtonElement>('.sidebar-dock-collapse');
  if (!button) return;
  const label = dockCollapseLabel(active);
  button.setAttribute('aria-expanded', String(!active));
  button.setAttribute('aria-label', label);
  button.title = label;
}

function setDockCollapsed(next: boolean): void {
  dockCollapsed = next;
  writeDockCollapsed(next);
  document.getElementById('app-body')?.classList.toggle('dock-collapsed', next);
  applyDockCollapseChrome();
  // Re-measure instantly: the indicator must not slide from the old width.
  syncDockIndicator(false);
}

/** Launch, visibility/focus regain and a once-a-minute re-check share this. */
function refreshSnowSeason(): void {
  if (!snowLayer) return;
  snowLayer.setEnabled(snowToggle.refresh(new Date()));
}

// Registered at module level, synchronously during evaluation: the host
// holds its restart notice pending until renderer_ready, and renderer_ready
// only fires after this module (and therefore this listener) has evaluated.
// Registering inside boot() would race that flush against boot's awaits.
// One interrupted Auto Tuning run gets one return trip: a duplicate notice
// for the same run id never reopens (or replaces) the modal twice.
let lastInterruptedRunId: string | null = null;
const refreshRecoveredRetest = createRecoveredRetestFlow({
  read: () => api.recoveredRetestStatus(),
  start: request => api.startRecoveredRetest(request),
  render: notice => toast('info', 'Recovered settings', notice.message, notice.action),
  confirm: message => window.confirm(message),
});
void refreshRecoveredRetest();
const waitForSelectedDevice = (): Promise<boolean> => new Promise((resolve) => {
  const ready = () => {
    const live = store.get();
    return Array.isArray(live.devices) && live.devices.length > 0 && live.deviceId !== null && live.deviceId !== undefined;
  };
  if (ready()) { resolve(true); return; }
  const timer = setTimeout(() => { unsubscribe(); resolve(ready()); }, 15000);
  const unsubscribe = store.subscribe(() => {
    if (ready()) { clearTimeout(timer); unsubscribe(); resolve(true); }
  });
});
api.onRenderProcessRestarted?.((payload) => {
  void refreshRecoveredRetest(payload);
  const process = payload?.process && payload.process !== 'unknown' ? payload.process : payload?.kind ?? 'WebView2 process';
  const run = payload?.interruptedRun;
  if (!run?.runId || (run.mode !== 'core' && run.mode !== 'vf')) {
    const recovery = payload?.recovery === 'restored' || payload?.recovery === 'already-stock'
      ? ' The pre-sweep GPU settings were restored.'
      : payload?.recovery && payload.recovery.startsWith('failed:')
        ? ' The pre-sweep restore could not be verified; it will be retried.'
        : '';
    toast('warn', 'Renderer restarted', process + ' stopped responding. The window was rebuilt.' + recovery);
    return;
  }
  if (run.runId === lastInterruptedRunId) return;
  lastInterruptedRunId = run.runId;
  const recoveryCode = payload?.recovery ?? '';
  const restored = recoveryCode === 'restored' || recoveryCode === 'already-stock';
  const error = recoveryCode.startsWith('failed:')
    ? recoveryCode.slice('failed:'.length).trim() || undefined
    : restored ? undefined : recoveryCode || undefined;
  window.location.hash = '#/tuning';
  void (async () => {
    const deviceReady = await waitForSelectedDevice();
    const live = store.get();
    const selected = deviceReady
      ? live.devices?.find((device) => device.id === live.deviceId) ?? null
      : null;
    const selectedKeys = selected
      ? [selected.deviceKey, ...(selected.deviceKeys ?? []), deviceHardwareKey(selected)]
      : [];
    if (!selected || !selectedKeys.includes(run.deviceKey)) {
      toast('error', 'Auto Tuning interrupted', restored
        ? 'Interrupted run restored. Open Auto Tuning on the Tuning page to review.'
        : 'Restore not verified. Open Auto Tuning to re-check or reset this GPU.');
      return;
    }
    // Reopen STOPPED on the interrupted tab. No runner starts here: a
    // failed restore opens blocked (alert + gated starts in the modal),
    // a verified restore opens with the stopped/restored status.
    showAutoOcModal({ store }, null, {
      initialMode: run.mode,
      interrupted: {
        runId: run.runId,
        mode: run.mode,
        outcome: restored ? 'restored' : 'failed',
        error,
        // The host's verified summary rides along untrusted; the modal
        // validates it (and an old host simply sends none).
        verified: run.verified ?? null,
      },
    });
  })();
});
let sidebarUpdateButton: HTMLButtonElement | null = null;

const CAPTURE_ENGINE_IDLE_MESSAGE = 'Capture engine is idle until you start recording.';
const INITIAL_RECORDING_STATUS: RecordingEngineState = {
  available: false,
  running: false,
  mode: null,
  startedAt: null,
  error: CAPTURE_ENGINE_IDLE_MESSAGE,
  encoders: [],
  audioInputs: [],
  audioOutputs: [],
  probeComplete: false,
  hotkeys: { registered: {}, conflicts: {}, error: null },
  instantReplaySave: { status: 'idle', error: null, outputPath: null, updatedAt: null },
};
let globalRecordingStatus: RecordingEngineState = INITIAL_RECORDING_STATUS;
let unsubscribeGlobalRecordingState: (() => void) | null = null;

function setGlobalRecordingStatus(next: RecordingEngineState): void {
  const startedAt = next.running
    ? Number.isFinite(next.startedAt) ? next.startedAt : globalRecordingStatus.startedAt ?? Date.now()
    : null;
  globalRecordingStatus = { ...next, startedAt };
  store.set({ recordingStatus: globalRecordingStatus });
}

// 1.0.1 Themes: apply a theme id to <html> + recolor the monitoring
// canvases NOW (N9 - drawMiniSeries reads the CSS vars at draw time; a theme
// switch must not wait for the next telemetry tick). The dataset write
// lives HERE (and in settings.ts), never in pure/theme.ts (N8 - that module
// stays DOM-free). An invalid id degrades to 'classic' (the same fallback
// the store applies). The query is kept in sync without a reload so a later
// navigation/reload bootstraps the current persisted theme.
export function applyTheme(theme: string): void {
  const normalized = isValidTheme(theme) ? theme : DEFAULT_THEME;
  document.documentElement.dataset.theme = normalized;
  try {
    const url = new URL(window.location.href);
    url.searchParams.set('theme', normalized);
    window.history.replaceState(window.history.state, '', `${url.pathname}${url.search}${url.hash}`);
  } catch {
    // A non-browser unit harness may not expose a mutable location/history.
  }
  redrawMonitoringGraphs();
  // Theme-dependent chrome: the intro belongs to the classic navbar only, so
  // a mid-play theme change restores it immediately; snow picks its palette;
  // the collapsed dock is a dock-only affordance.
  navIntroRun?.cancel();
  snowLayer?.refreshTheme();
  applyDockCollapseChrome();
  syncDockIndicator(false);
}
let featuresetSwapInFlight = false;

/**
 * Keep one live telemetry lane for every physical adapter. The selected
 * adapter owns the normal telemetry session; the remaining adapters use the
 * identity-bound secondary lanes that already power the overlay. Reissuing
 * the complete list on selection changes also moves the previous focus into
 * the secondary set without leaving a stale lane behind.
 */
async function configureDashboardTelemetry(
  focusedId: number | null,
  devices: Array<{ id: number; deviceKey?: string; deviceKeys?: string[] | null }>,
): Promise<void> {
  // Secondary lanes are requested by durable identity. Numeric session ids
  // can be reassigned after an inventory refresh, which used to make the
  // dashboard ask the overlay lane for the wrong physical adapter.
  const focused = devices.find((device) => device.id === focusedId);
  const focusedKeys = new Set([
    focused?.deviceKey,
    ...(Array.isArray(focused?.deviceKeys) ? focused.deviceKeys : []),
  ].filter((key): key is string => typeof key === 'string' && key.trim().length > 0));
  const secondaryKeys = devices
    .filter((device) => device.id !== focusedId)
    .map((device) => device.deviceKey ?? device.deviceKeys?.[0] ?? null)
    .filter((key): key is string => typeof key === 'string' && key.trim().length > 0)
    .filter((key) => !focusedKeys.has(key));
  try {
    await api.overlayTelemetryStart({ owner: 'dashboard', deviceKeys: secondaryKeys });
  } catch (err) {
    toast('warn', 'Telemetry', `Additional GPU telemetry could not start: ${err instanceof Error ? err.message : String(err)}`);
  }
}

const header = new GpuHeader(document.getElementById('gpu-header') as HTMLElement, store, {
  downloadIndicator: driverDownloadIndicator,
  // M2D: the mock featureset swap re-reads caps + state + device + health in
  // main (one mock:set-featureset round trip) and re-renders the whole page
  // so ranges/units/controls/monitoring all update live. Mock mode only.
  // M4-F (F1): the swap response carries a SINGLE caps/state pair (device 0
  // of the rebuilt list) - with a non-zero device selected (the 2-device
  // mock session) the CURRENT device's pair is re-read so the current
  // deviceId is NEVER paired with device-0's ranges (device 1 stays the
  // arc-igpu line across a swap - pairing it with b580's percent ranges
  // would render the wrong surface).
  onFeaturesetSwap: async (id: string) => {
    // 1.0.1 no-Intel round (m5): the swap is a NO-OP in the no-device mode -
    // a swap would store caps/state into the no-Intel store and break the
    // presentation (the dropdown itself is hidden there too).
    const before = store.get();
    if (before.noIntel || featuresetSwapInFlight) return;
    featuresetSwapInFlight = true;
    const warn = (title: string, message: string) => toast('warn', title, message);
    let swapApplied = false;
    let targetId: number | null = null;
    let targetTelemetryStarted = false;
    try {
      // Stop the old numeric session before main rebuilds the list. The
      // returned devices get fresh ids, so leaving this service alive would
      // keep polling the old id after a stable-key reorder.
      await stopTelemetry(api, before.deviceId, warn, { expectReplacement: true });
      let out;
      try {
        out = await api.mockSetFeatureset(id);
      } catch (err) {
        // A failed swap leaves the existing renderer selection in place;
        // restore its session rather than leaving telemetry stopped.
        await startTelemetry(api, before.deviceId, warn, { completesHandoff: true });
        throw err;
      }
      swapApplied = true;
      // The returned list has freshly assigned session ids. Read-only or
      // unsupported selections keep their durable identity so the no-tuning
      // surface survives; writable selections follow the requested physical
      // slot instead of sticking to a same-key secondary row.
      const selected = before.devices.find((device) => device.id === before.deviceId);
      const selectedKey = selected?.deviceKey ?? null;
      const preserveSelected = selected?.synthetic === true
        || selected?.backendKind === 'os'
        || before.caps?.overclockingSupported === false
        || (before.caps !== null && !Object.values(before.caps.controls).some(Boolean));
      const selection = resolveFeaturesetSwapSelection(
        out.devices,
        selectedKey,
        out.activeDeviceKey ?? null,
        preserveSelected,
      );
      const target = selection.device;
      if (!target) throw new Error('the featureset returned no devices');
      targetId = target.id;
      const caps = await api.getCapabilities(target.id);
      const state = await api.getCurrentSettings(target.id);
      // Start exactly one service for the freshly resolved session id.
      targetTelemetryStarted = await startTelemetry(api, target.id, warn, { completesHandoff: true });
      await configureDashboardTelemetry(target.id, out.devices);
      // If the old stable key disappeared, persist the visible fallback so
      // the next boot does not resurrect the stale selection.
      if (!selection.preserved) {
        try {
          await api.deviceSet({ deviceId: target.id, deviceKey: target.deviceKey });
        } catch (err) {
          warn('GPU selection', `The fallback selection could not be saved for this session (${err instanceof Error ? err.message : String(err)})`);
        }
      }
      store.set({
        devices: out.devices,
        deviceId: target.id,
        caps,
        state,
        latestSample: null,
        latestSamples: {},
        health: out.health,
        featuresetId: out.featureset.id,
        // M2D: the swap replaces the boot registry date with the featureset's
        // own (null when unverified) - the device card must never pair the
        // new driver version with the boot featureset's stale date.
        driverDate: out.driverDate ?? null,
      });
      try {
        const ready = await mainSelectionGenerationReady;
        if (ready) {
          mainSelectionGeneration += 1;
          await api.deviceSelectionPush({
            deviceId: target.id,
            deviceKey: target.deviceKey ?? null,
            selectionGeneration: mainSelectionGeneration,
            caps,
            state,
          });
        }
      } catch (err) {
        toast('warn', 'GPU selection', `The other window could not be updated: ${err instanceof Error ? err.message : String(err)}`);
      }
      renderPage(currentPage());
    } catch (err) {
      if (swapApplied) {
        // A post-swap read/start/render failure must not strand the old
        // session without telemetry. Stop a successfully started target
        // before restoring the previous session, best effort.
        if (targetTelemetryStarted && targetId !== null) {
          await stopTelemetry(api, targetId, warn, { expectReplacement: true });
        }
        await startTelemetry(api, before.deviceId, warn, { completesHandoff: true });
      }
      toast('error', 'Featureset swap failed', err instanceof Error ? err.message : String(err));
    } finally {
      featuresetSwapInFlight = false;
    }
  },
});

// The main renderer owns this sequence. It lets ipc-core distinguish a late
// push from an older switch even when deviceSet persistence failed. The
// handshake seeds the counter after a renderer reload, while ipc-core keeps
// the latest value in the main process.
let mainSelectionGeneration = -1;
const mainSelectionGenerationReady = api.deviceSelectionGenerationGet()
  .then(({ generation }) => {
    if (!Number.isInteger(generation) || generation < -1) throw new Error('invalid selection generation');
    mainSelectionGeneration = generation;
    return true;
  })
  .catch((err) => {
    toast('warn', 'GPU selection', `Could not synchronize selection generation: ${err instanceof Error ? err.message : String(err)}`);
    return false;
  });
export const selectDevice = createDeviceSwitcher({
  api,
  store,
  onSwitched: (id) => {
    renderPage(currentPage());
    void configureDashboardTelemetry(id, store.get().devices);
    void mainSelectionGenerationReady.then((ready) => {
      if (!ready || id === null) return;
      const live = store.get();
      // A newer local switch may have completed while the reload handshake
      // was pending; never publish the superseded device pair.
      if (live.deviceId !== id || !live.caps || !live.state) return;
      const selected = live.devices.find((device) => device.id === id);
      const selectionGeneration = ++mainSelectionGeneration;
      return api.deviceSelectionPush({
        deviceId: id,
        deviceKey: selected?.deviceKey ?? null,
        selectionGeneration,
        caps: live.caps,
        state: live.state,
      }).catch((err) => toast('warn', 'GPU selection', `The other window could not be updated: ${err instanceof Error ? err.message : String(err)}`));
    });
  },
  warn: (title, message) => toast('warn', title, message),
  queueWhileInFlight: true,
});

// M31: only the main renderer consumes panel requests. Durable-key
// resolution happens against the current inventory; the existing switcher
// remains the sole telemetry stop/start + persistence owner. Requests that
// arrive during boot are coalesced and replayed after the boot owner settles.
let mainBootComplete = false;
let queuedDeviceSelectionKey: string | null = null;
function requestDeviceSelection(deviceKey: string): void {
  if (!mainBootComplete) {
    queuedDeviceSelectionKey = deviceKey;
    return;
  }
  const target = store.get().devices.find((device) => device.deviceKey === deviceKey);
  if (!target) {
    toast('warn', 'GPU selection', 'The requested GPU is no longer available.');
    return;
  }
  void selectDevice(target.id);
}
api.onDeviceSelectionRequested((payload) => {
  if (!payload || typeof payload.deviceKey !== 'string') return;
  requestDeviceSelection(payload.deviceKey);
});
api.onDeviceSelectionUpdated((payload) => {
  if (!payload?.caps || !payload?.state || !Number.isInteger(payload.deviceId)) return;
  const live = store.get();
  const target = live.devices.find((device) => device.id === payload.deviceId
    && (payload.deviceKey === null || device.deviceKey === payload.deviceKey));
  if (!target) return;
  if (live.deviceId === payload.deviceId
    && live.caps === payload.caps
    && live.state === payload.state) return;
  store.set({
    deviceId: payload.deviceId,
    caps: payload.caps,
    state: payload.state,
    ocMode: payload.caps.ocMode === 'advanced' || payload.caps.ocMode === 'stock'
      ? payload.caps.ocMode
      : live.ocMode,
    latestSample: live.latestSamples[target.deviceKey ?? deviceHardwareKey(target)] ?? null,
    lastApply: null,
    osGpu: target.osController ?? null,
  });
  renderPage(currentPage());
});
const ocModeRefreshRevisions = new Map<string, number>();
api.onOcModeUpdated((payload) => {
  if (!payload || !Number.isInteger(payload.deviceId)
    || (payload.ocMode !== 'stock' && payload.ocMode !== 'advanced')
    || !Number.isInteger(payload.revision)) return;
  const live = store.get();
  const target = live.devices.find((device) => device.id === payload.deviceId
    && (device.deviceKey ?? null) === payload.deviceKey);
  const revisionKey = payload.deviceKey ?? `id:${payload.deviceId}`;
  const lastRevision = ocModeRefreshRevisions.get(revisionKey) ?? 0;
  if (payload.revision <= lastRevision) return;
  // Record every delivered revision, even when its GPU is not focused. If
  // the user returns to that GPU later, an already-consumed refresh must not
  // be mistaken for a new one.
  ocModeRefreshRevisions.set(revisionKey, payload.revision);
  // A mode readback is not a selection request. Ignore a late response for a
  // GPU that is no longer focused, even if its numeric session id is reused.
  const selected = live.devices.find((device) => device.id === live.deviceId);
  if (!target || live.deviceId !== payload.deviceId
    || (selected?.deviceKey ?? null) !== payload.deviceKey) return;
  store.set({
    caps: payload.caps,
    state: payload.state,
    ocMode: payload.ocMode,
  });
});
let current: Page | null = null;

function renderPage(id: PageId) {
  // A hidden tab keeps its route but must not render; a direct hash or a
  // toggle while the page is active returns to the always-visible dashboard.
  if (isTabHidden(id)) {
    if (currentPage() !== 'dashboard') window.location.hash = '#/dashboard';
    return;
  }
  const container = document.getElementById('page') as HTMLElement;
  const samePage = current?.id === id;
  // M2b review F4: the page being left stops its timers/subscriptions
  // (e.g. Monitoring's FPS poll) before the next page renders.
  current?.leave?.();
  if (!samePage) {
    // Invalidate offsets while the old descendants are still attached, then
    // drop the previous page's DOM immediately. Page modules also release
    // their timers, canvases and media in leave(); this guarantees the
    // detached tree is not kept alive by the shell.
    resetScrollPositions(container);
    clear(container);
  }
  // Shared dropdown menus are portaled to document.body. Close the active
  // portal before replacing the page or device surface so stale options and
  // focus state cannot survive a navigation/rerender.
  closeDropdownMenus();
  const page = PAGES[id] ?? dashboardPage;
  current = page;
  try {
    if (samePage) preserveScrollPositions(container, () => page.render(container, { store, selectDevice }));
    else page.render(container, { store, selectDevice });
  } catch (err) {
    clear(container);
    container.append(el('p', { class: 'text-error', text: `Page failed to render: ${err instanceof Error ? err.message : String(err)}` }));
  }
}

window.addEventListener(HIDDEN_TABS_EVENT, () => {
  const page = currentPage();
  if (isTabHidden(page)) {
    window.location.hash = '#/dashboard';
    return;
  }
  renderSidebar();
  renderPage(page);
  syncDockIndicator(false);
});

// Minimized or occluded windows keep only the shell. The active page stops
// its timers, charts, canvases and media in leave(); returning rebuilds it
// from the persisted store instead of keeping the old DOM alive.
let pageSuspended = false;
function suspendActivePage(): void {
  if (pageSuspended) return;
  pageSuspended = true;
  current?.leave?.();
  current = null;
  const container = document.getElementById('page');
  if (container) clear(container);
}
function resumeActivePage(): void {
  if (!pageSuspended) return;
  pageSuspended = false;
  renderPage(currentPage());
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') suspendActivePage();
  else resumeActivePage();
});

const SIDEBAR_WIDTH_KEY = 'arcpower.sidebar.width.v1';
const SIDEBAR_MIN_WIDTH = 64;
const SIDEBAR_MAX_WIDTH = 224;
const SIDEBAR_DEFAULT_WIDTH = 184;
const SIDEBAR_PRE_REDESIGN_DEFAULT_WIDTH = 224;
// Compact at width <= 175. Expanded starts at 176px, where the content box
// (sidebar width minus 20px padding) is 156px and holds Settings (~92px),
// the gaps, the 24px snow circle, and a 24px version row. 153–165px still
// let a wrapped update icon overlap the circle.
const SIDEBAR_COMPACT_WIDTH = 175;

function readSidebarWidth(): number {
  try {
    const stored = Number(localStorage.getItem(SIDEBAR_WIDTH_KEY));
    if (!Number.isFinite(stored) || stored < SIDEBAR_MIN_WIDTH || stored > SIDEBAR_MAX_WIDTH) return SIDEBAR_DEFAULT_WIDTH;
    const rounded = Math.round(stored);
    return rounded === SIDEBAR_PRE_REDESIGN_DEFAULT_WIDTH ? SIDEBAR_DEFAULT_WIDTH : rounded;
  } catch { return SIDEBAR_DEFAULT_WIDTH; }
}

function applySidebarWidth(body: HTMLElement, width: number, persist = false): void {
  const safeWidth = Math.max(SIDEBAR_MIN_WIDTH, Math.min(SIDEBAR_MAX_WIDTH, Math.round(width)));
  body.style.setProperty('--sidebar-width', `${safeWidth}px`);
  body.dataset.sidebarCompact = String(safeWidth <= SIDEBAR_COMPACT_WIDTH);
  const separator = body.querySelector<HTMLElement>('.sidebar-resize-handle');
  if (separator) {
    separator.setAttribute('aria-valuenow', String(safeWidth));
    separator.setAttribute('aria-valuetext', safeWidth <= SIDEBAR_COMPACT_WIDTH ? `Compact sidebar, ${safeWidth} pixels` : `Sidebar, ${safeWidth} pixels`);
  }
  if (persist) {
    try { localStorage.setItem(SIDEBAR_WIDTH_KEY, String(safeWidth)); } catch { /* keep the current session setting */ }
  }
}

function installSidebarResize(): void {
  const body = document.getElementById('app-body') as HTMLElement | null;
  const sidebar = document.getElementById('sidebar') as HTMLElement | null;
  const shell = document.getElementById('shell') as HTMLElement | null;
  if (!body || !sidebar || !shell || body.querySelector('.sidebar-resize-handle')) return;
  const handle = el('div', {
    class: 'sidebar-resize-handle', role: 'separator', tabindex: 0, 'aria-label': 'Resize sidebar',
    'aria-orientation': 'vertical', 'aria-valuemin': SIDEBAR_MIN_WIDTH, 'aria-valuemax': SIDEBAR_MAX_WIDTH,
    title: 'Drag to resize the sidebar. Use the arrow keys for finer steps.',
  }) as HTMLDivElement;
  body.insertBefore(handle, shell);
  applySidebarWidth(body, readSidebarWidth());
  let dragStartX = 0;
  let dragStartWidth = 0;
  handle.addEventListener('pointerdown', (event: PointerEvent) => {
    if (event.button !== 0) return;
    dragStartX = event.clientX;
    dragStartWidth = sidebar.getBoundingClientRect().width;
    handle.classList.add('is-dragging');
    handle.setPointerCapture(event.pointerId);
    event.preventDefault();
  });
  handle.addEventListener('pointermove', (event: PointerEvent) => {
    if (!handle.hasPointerCapture(event.pointerId)) return;
    applySidebarWidth(body, dragStartWidth + event.clientX - dragStartX);
  });
  const finishDrag = (event: PointerEvent): void => {
    if (!handle.hasPointerCapture(event.pointerId)) return;
    handle.releasePointerCapture(event.pointerId);
    handle.classList.remove('is-dragging');
    applySidebarWidth(body, sidebar.getBoundingClientRect().width, true);
  };
  handle.addEventListener('pointerup', finishDrag);
  handle.addEventListener('pointercancel', finishDrag);
  handle.addEventListener('keydown', (event: KeyboardEvent) => {
    let width = sidebar.getBoundingClientRect().width;
    if (event.key === 'ArrowLeft') width -= event.shiftKey ? 24 : 8;
    else if (event.key === 'ArrowRight') width += event.shiftKey ? 24 : 8;
    else if (event.key === 'Home') width = SIDEBAR_MIN_WIDTH;
    else if (event.key === 'End') width = SIDEBAR_MAX_WIDTH;
    else return;
    event.preventDefault();
    applySidebarWidth(body, width, true);
  });
}

function sidebarVersionLabel(version: string): string {
  if (!version || version === '0.0.0') return '';
  return displayVersion(version).replace(/^Arc Power Ver\.\s*/, '');
}

function updateSidebarVersion(): void {
  const version = store.get().appVersion;
  const versionNode = document.querySelector<HTMLElement>('.sidebar-app-version');
  if (versionNode) {
    versionNode.textContent = sidebarVersionLabel(version);
    versionNode.hidden = versionNode.textContent.length === 0;
    versionNode.title = displayVersion(version);
  }
  const settingsLink = document.querySelector<HTMLAnchorElement>('.sidebar-footer-settings');
  if (settingsLink) settingsLink.title = versionNode?.textContent
    ? `Settings · ${displayVersion(version)}`
    : 'Settings';
}

function createUpdaterControl(): HTMLButtonElement {
  const check = svgEl('svg', { class: 'icon-update-check', width: 14, height: 14, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' });
  check.append(
    svgEl('path', { d: 'M21 12a9 9 0 1 1-6.219-8.56' }),
    svgEl('polyline', { points: '21 3 21 9 15 9' }),
  );
  const download = svgEl('svg', { class: 'icon-update-download', width: 14, height: 14, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' });
  download.append(
    svgEl('path', { d: 'M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4' }),
    svgEl('polyline', { points: '7 10 12 15 17 10' }),
    svgEl('line', { x1: 12, y1: 15, x2: 12, y2: 3 }),
  );
  const done = svgEl('svg', { class: 'icon-update-done', width: 14, height: 14, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' });
  done.append(svgEl('polyline', { points: '20 6 9 17 4 12' }));
  const button = el('button', {
    class: 'titlebar-update-btn sidebar-update-btn',
    id: 'titlebar-update-btn',
    type: 'button',
    title: 'Check for updates',
    'aria-label': 'Check for updates',
  }, [check, download, done]) as HTMLButtonElement;
  initUpdaterControl(button);
  return button;
}

/** Trailing dock affordance: collapse to icons / expand with labels. */
function createDockCollapseControl(): HTMLButtonElement {
  const icon = svgEl('svg', {
    viewBox: '0 0 24 24', width: 14, height: 14, fill: 'none', stroke: 'currentColor',
    'stroke-width': 1.8, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true',
  });
  icon.append(
    svgEl('path', { d: 'M13 6l-5 6 5 6' }),
    svgEl('path', { d: 'M19 6l-5 6 5 6' }),
  );
  return el('button', {
    class: 'sidebar-dock-collapse',
    type: 'button',
    'aria-expanded': 'true',
    'aria-label': 'Collapse dock to icons',
    title: 'Collapse dock to icons',
    onClick: () => setDockCollapsed(!dockCollapsed),
  }, [icon]) as HTMLButtonElement;
}

// Driver Library is a contextual page reached from the Dashboard's Intel
// GPU card, not a sidebar tab. When it is active, softly mark its parent
// (Dashboard) so the sidebar still answers "where am I?" - without claiming
// that Dashboard is the current page (no aria-current, no .active class).
const DERIVED_NAV_PARENT: Partial<Record<PageId, PageId>> = {
  'driver-library': 'dashboard',
  rgb: 'dashboard',
};

function renderSidebar() {
  const nav = document.getElementById('sidebar') as HTMLElement;
  const active = currentPage();
  const parent = DERIVED_NAV_PARENT[active] ?? null;
  sidebarUpdateButton ??= createUpdaterControl();
  // The sliding dock pill survives sidebar rebuilds so its inline
  // position persists across navigations (see syncDockIndicator).
  const existingIndicator = nav.querySelector<HTMLElement>('.dock-active-indicator');
  clear(nav);
  // Settings stays at the foot of the navigation. Tweaks and the Driver
  // Library remain discoverable from the main menu as well as their existing
  // contextual entry points.
  const navIds = PAGE_IDS.filter((id) => id !== 'settings' && id !== 'driver-library' && id !== 'rgb'
    && !readHiddenTabs().has(id));
  nav.append(
    el('div', { class: 'sidebar-brand' }, [
      el('img', { class: 'sidebar-brand-logo', src: '../assets/ArcPowerIcon.png', alt: '' }),
      el('span', { class: 'sidebar-brand-arc', text: 'Arc ' }),
      el('span', { class: 'sidebar-brand-power', text: 'Power' }),
    ]),
    el('nav', { class: 'sidebar-nav' }, navIds.map((id) =>
      el('a', {
        class: `sidebar-link${id === active ? ' active' : ''}${id === parent ? ' active-parent' : ''}`,
        href: `#/${id}`,
        'aria-label': NAV_LABELS[id],
        title: NAV_LABELS[id],
        'aria-current': id === active ? 'page' : undefined,
        'data-nav-parent': id === parent ? 'true' : undefined,
      }, [
        // M4-D: one fitting icon per tab, left of the name.
        el('span', { class: `sidebar-icon sidebar-icon-${id}` }),
        el('span', { class: 'sidebar-link-label', text: NAV_LABELS[id] }),
      ]),
    )),
    el('div', { class: 'sidebar-footer' }, [
      el('div', { class: 'sidebar-footer-links' }, [
        el('a', {
          class: `sidebar-link sidebar-footer-settings${active === 'settings' ? ' active' : ''}`,
          href: '#/settings',
          'aria-label': 'Settings',
          title: 'Settings',
        }, [
          el('span', { class: 'sidebar-icon sidebar-icon-settings' }),
          el('span', { class: 'sidebar-link-label', text: NAV_LABELS.settings }),
        ]),
        snowToggle.button,
        el('div', { class: 'sidebar-version-group' }, [
          el('span', { class: 'sidebar-app-version', 'aria-hidden': 'true' }),
          sidebarUpdateButton,
        ]),
        createDockCollapseControl(),
      ]),
    ]),
  );
  nav.prepend(existingIndicator ?? el('span', { class: 'dock-active-indicator', 'aria-hidden': 'true' }));
  initUpdaterControl(sidebarUpdateButton);
  installSidebarResize();
  updateSidebarVersion();
  applyDockCollapseChrome();
}

/**
 * Sliding dock pill: positions the shared gradient indicator over the
 * active dock item. The indicator element is preserved across
 * renderSidebar() rebuilds, so its inline left/width carry the previous
 * pill position and the CSS transition slides it to the new item on
 * navigation. Programmatic repositions (first placement, resize,
 * hidden-tab changes, font load) run under .dock-pill-instant so they
 * never animate. If the active item cannot be measured, the ready
 * class is dropped and the dock falls back to the static active-pill
 * gradients in styles.css.
 */
function syncDockIndicator(animate: boolean): void {
  const dock = document.getElementById('sidebar');
  const indicator = dock?.querySelector<HTMLElement>('.dock-active-indicator');
  const active = dock?.querySelector<HTMLElement>('.sidebar-link.active');
  if (!dock || !indicator || !active) return;
  if (document.documentElement.dataset.theme === 'classic') {
    // Arc Classic uses the pre-dock sidebar: no sliding pill, static
    // active treatment only. The ResizeObserver/font syncs land here too.
    dock.classList.remove('dock-indicator-ready');
    indicator.style.display = 'none';
    return;
  }
  const dockRect = dock.getBoundingClientRect();
  const activeRect = active.getBoundingClientRect();
  if (!activeRect.width || !activeRect.height) {
    dock.classList.remove('dock-indicator-ready');
    indicator.style.display = 'none';
    return;
  }
  const firstPlace = !dock.classList.contains('dock-indicator-ready');
  const instant = !animate || firstPlace;
  if (instant) indicator.classList.add('dock-pill-instant');
  indicator.style.display = '';
  // Absolute positioning is relative to the dock padding box, so the
  // border widths come off the rect diff for an exact fit.
  const dockStyle = getComputedStyle(dock);
  const borderLeft = Number.parseFloat(dockStyle.borderLeftWidth) || 0;
  const borderTop = Number.parseFloat(dockStyle.borderTopWidth) || 0;
  indicator.style.left = `${activeRect.left - dockRect.left - borderLeft}px`;
  indicator.style.top = `${activeRect.top - dockRect.top - borderTop}px`;
  indicator.style.width = `${activeRect.width}px`;
  indicator.style.height = `${activeRect.height}px`;
  if (instant) {
    void indicator.offsetWidth;
    indicator.classList.remove('dock-pill-instant');
  } else {
    // The rebuilt active label starts at its new colour in the same
    // frame; hold it at the inactive colour for one frame so the CSS
    // colour transition carries it to --on-accent with the slide.
    active.classList.add('dock-label-pending');
    void active.offsetWidth;
    requestAnimationFrame(() => active.classList.remove('dock-label-pending'));
  }
  dock.classList.add('dock-indicator-ready');
}

// --- First-launch changelog wiring (Slice 3) ---------------------------------
// Pure decision/rendering lives in pure/changelog.ts + changelog-dialog.ts;
// this block only drives boot-time timing, the modal queue, and mark-seen.
let resolveBootWaiverSettled: () => void = () => {};
const bootWaiverSettled = new Promise<void>((resolve) => { resolveBootWaiverSettled = resolve; });
let bootWaiverSettledDone = false;
// True once the boot waiver dialog is actually on screen: the navbar intro
// then waits for the accept/decline decision plus a short beat.
let bootWaiverShown = false;
/** Resolved once the boot waiver branch has fully completed (all outcomes). */
function settleBootWaiver(): void {
  if (bootWaiverSettledDone) return;
  bootWaiverSettledDone = true;
  resolveBootWaiverSettled();
}

type QueuedChangelogDialog = Parameters<typeof openChangelogDialog>[0];
let pendingChangelogDialog: QueuedChangelogDialog | null = null;
let changelogDialogOpenerRunning = false;

function isOtherModalOpen(): boolean {
  try {
    return document.querySelector('#modal-root [aria-modal="true"], #auto-oc-modal-root [aria-modal="true"]') !== null;
  } catch { return false; }
}

async function openQueuedChangelogDialog(): Promise<void> {
  if (changelogDialogOpenerRunning) return;
  changelogDialogOpenerRunning = true;
  try {
    await bootWaiverSettled;
    while (pendingChangelogDialog) {
      const opts = pendingChangelogDialog;
      // Never two aria-modal overlays: wait out the waiver / any other modal.
      if (isChangelogDialogOpen() || isOtherModalOpen()) {
        await new Promise<void>((resolve) => setTimeout(resolve, 200));
        continue;
      }
      pendingChangelogDialog = null;
      await openChangelogDialog(opts).catch(() => { /* dialog surface only */ });
    }
  } catch {
    // The queue must never reject into boot.
  } finally {
    changelogDialogOpenerRunning = false;
  }
}

function queueChangelogDialog(opts: QueuedChangelogDialog): void {
  // Second trigger while the changelog is open = no-op.
  if (isChangelogDialogOpen()) return;
  pendingChangelogDialog = opts;
  void openQueuedChangelogDialog();
}

function openChangelogPreview(): void {
  // Preview entry (query flag): fixture only. This path intentionally never
  // calls api.changelogLatest() and passes no onExplicitDismiss, so a preview
  // dismiss writes nothing and performs no network fetch.
  queueChangelogDialog({
    version: PREVIEW_CHANGELOG.version,
    name: PREVIEW_CHANGELOG.name,
    body: PREVIEW_CHANGELOG.body,
    htmlUrl: PREVIEW_CHANGELOG.htmlUrl,
    mode: 'preview',
    notice: PREVIEW_CHANGELOG.notice,
  });
}

export async function markChangelogVersionSeen(version: string): Promise<void> {
  try {
    await api.profilesSettingsSave({ lastSeenChangelogVersion: version });
  } catch (err) {
    console.warn('[changelog] could not save lastSeenChangelogVersion', err);
  }
}

/**
 * Startup navbar intro (classic navbar only): detached, decorative, and
 * never a tuning-run start. It resolves when the intro finishes, is skipped,
 * deferred or cancelled; only a completed play (or reduced motion) writes the
 * durable navIntroSeenVersion marker.
 */
async function startNavIntro(
  currentVersion: unknown,
  seenVersion: unknown,
  firstPaint: Promise<void>,
): Promise<void> {
  await firstPaint;
  // The intro must not play behind the warranty waiver: wait for the boot
  // waiver branch to settle, then hold one quiet second after a decision
  // the user actually made. A vacuous settle (already accepted, no waiver
  // device) adds no delay.
  await bootWaiverSettled;
  const waiverDelay = navIntroWaiverDelayMs(bootWaiverShown);
  if (waiverDelay > 0) await new Promise<void>((resolve) => setTimeout(resolve, waiverDelay));
  const sidebar = document.getElementById('sidebar');
  if (!sidebar) return;
  const run = runNavIntro({
    document,
    window,
    sidebar,
    currentVersion,
    seenVersion,
    compactSidebar: (document.getElementById('app-body') as HTMLElement | null)?.dataset.sidebarCompact === 'true',
    changelogOpen: isChangelogDialogOpen(),
    saveSeen: async (version) => {
      await api.profilesSettingsSave({ navIntroSeenVersion: version });
    },
    onWarning: (message) => console.warn(message),
  });
  navIntroRun = run;
  try {
    await run.promise;
  } finally {
    if (navIntroRun === run) navIntroRun = null;
  }
}

let changelogBootStarted = false;
async function runBootChangelog(
  input: { current: unknown; lastSeen: unknown },
  firstPaint: Promise<void>,
  beforeDialog: Promise<void> = Promise.resolve(),
): Promise<void> {
  if (changelogBootStarted) return;
  changelogBootStarted = true;
  try {
    await firstPaint;
    const decision = decideChangelog({ current: input.current, lastSeen: input.lastSeen });
    if (decision.action === 'noop') return;
    if (decision.action === 'seed') {
      if (input.lastSeen !== decision.version) await markChangelogVersionSeen(decision.version);
      return;
    }
    // fetch: exactly once. Failure/null/malformed -> no window, NO mark-seen
    // (the next launch retries instead of permanently swallowing the notes).
    let payload: Awaited<ReturnType<typeof api.changelogLatest>>;
    try {
      payload = await api.changelogLatest();
    } catch { return; }
    if (!payload || typeof payload !== 'object') return;
    const parsed = parseStrictVersion(payload.version);
    if (!parsed || (parsed.major === 0 && parsed.minor === 0 && parsed.patch === 0)) return;
    const payloadVersion = parsed.major + '.' + parsed.minor + '.' + parsed.patch;
    if (payloadVersion !== decision.version) {
      // A different release than the running build: silently seed current so
      // a later matching release still shows exactly once.
      await markChangelogVersionSeen(decision.version);
      return;
    }
    // The navbar intro always comes first; only the fetch path waits.
    await beforeDialog;
    let dismissMarked = false;
    queueChangelogDialog({
      version: decision.version,
      previousVersion: decision.previousVersion,
      name: typeof payload.name === 'string' ? payload.name : null,
      body: typeof payload.body === 'string' ? payload.body : '',
      // The dialog re-validates too; validate here so only the pinned
      // github.com/YamsSE/Arc-Power shape can ever carry a link button.
      htmlUrl: validateReleaseHtmlUrl(payload.htmlUrl),
      mode: 'release',
      onExplicitDismiss: () => {
        if (dismissMarked) return;
        dismissMarked = true;
        void markChangelogVersionSeen(decision.version);
      },
    });
  } catch (err) {
    console.warn('[changelog] boot check failed; continuing startup', err);
  }
}

let rgbStartupHookRan = false;

/**
 * Intel LE startup RGB profile (detached, once per launch): sends the
 * startup profile's static zones once, or — user override — STREAMS
 * its effect when the profile is effect-armed with targets (restore
 * snapshot = the profile's own static zones). Skips silently when
 * unavailable, no LE board, or no startup profile. Failure records
 * rgbStartupResult + exactly one warn toast; success is silent.
 */
async function applyStartupRgbProfile(devices: Array<{ id: number; pciDeviceId?: unknown; pciSubsysVendorId?: unknown; pciSubsysId?: unknown }>): Promise<void> {
  if (rgbStartupHookRan) return;
  rgbStartupHookRan = true;
  let list;
  try {
    list = await api.rgbProfileList();
  } catch {
    return;
  }
  const decision = rgbStartupDecision({ devices, list });
  if (decision.action === 'skip') return;
  const profile = decision.profile;
  const isEffect = decision.action === 'play-effect';
  const fail = (): void => {
    store.set({ rgbStartupResult: { status: 'failed', profileName: profile.name, effect: isEffect, at: Date.now() } });
    toast('warn', 'Startup RGB profile not applied', isEffect
      ? `Could not start "${profile.name}" at startup. Open the RGB page to apply it manually.`
      : `Could not send "${profile.name}" to the card at startup. Open the RGB page to apply it manually.`);
  };
  let ready = false;
  try {
    const status = await api.intelRgbStatus();
    ready = (status as { state?: unknown } | null)?.state === 'native-ready';
  } catch {
    ready = false;
  }
  if (!ready) {
    fail();
    return;
  }
  try {
    if (isEffect) {
      await api.intelRgbEffectPlay(rgbEffectPlayPayload({
        effect: profile.effect.kind,
        colourHex: profile.effect.colourHex,
        speed: profile.effect.speed,
        targets: profile.effect.targets,
        zones: profile.zones,
        restoreZones: profile.zones,
      }));
    } else {
      await api.intelRgbSet({ zones: rgbZonesPayload(profile.zones) });
    }
    // Success is silent, but the applied zones seed the RGB page's
    // acknowledged state so it can honestly say "applied" later.
    store.set({ rgbStartupResult: { status: 'applied', profileName: profile.name, effect: isEffect, zones: profile.zones, at: Date.now() } });
  } catch {
    fail();
  }
}

async function boot() {
  // M17d (Run E): the --profile-boot harness marks. The main process passes
  // the flag via the window load query (the sandboxed renderer has no env
  // access); without it these lines never print (product runs stay silent).
  // first-paint = the double-rAF right after the first paint completes.
  const profileBoot = new URLSearchParams(window.location.search).get('profileBoot') === '1';
  const pb = (name: string) => {
    if (profileBoot) console.log(`[profile-boot] renderer:${name}`);
  };
  if (profileBoot) requestAnimationFrame(() => requestAnimationFrame(() => pb('first-paint')));
  // First-launch changelog: same double-rAF first-paint precedent, awaited by
  // the detached boot check so it never extends the boot-critical path.
  const firstPaint = new Promise<void>((resolve) => {
    if (typeof requestAnimationFrame !== 'function') { resolve(); return; }
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

  // M4-D: the integrated title bar (frameless window) - the window
  // buttons + the maximized-state icon subscription. Static markup, wired
  // before the boot sequence so the buttons work immediately.
  initTitlebar();
  // Intel driver downloads: one controller init + shell subscription for the
  // session. The indicator renders nothing while idle, so #gpu-header stays
  // hidden at rest; completion/failure toasts are emitted by the indicator.
  initDriverDownloads();
  driverDownloadIndicator.update(getDriverDownloads());
  subscribeDriverDownloads((downloads) => driverDownloadIndicator.update(downloads));
  // M25/M52: check independently of the GPU bootstrap. A device/driver
  // probe must never prevent the user from seeing a release notification.
  void startupUpdateCheck();

  // Keep the recording state in the store for dashboard and recording-page
  // actions, without showing a persistent status tile.
  if (!unsubscribeGlobalRecordingState) {
    unsubscribeGlobalRecordingState = api.onRecordingStateUpdated((next) => setGlobalRecordingStatus(next));
  }
  void api.recordingStatus().then((next) => {
    setGlobalRecordingStatus(next);
  }).catch(() => {
    // The initial store status keeps capture actions available to the page.
  });

  store.subscribe((changed) => {
    // Telemetry samples arrive ~1.7 Hz x lanes and never feed the GPU header;
    // only rebuild it when one of its own slots changed.
    if (headerNeedsRender(changed)) header.render();
    if (current?.onUpdate) {
      const container = document.getElementById('page') as HTMLElement;
      const page = current;
      try {
        // Telemetry-only ticks refresh bindings/canvas in place - no
        // structural replacement happens, so capturing scroll positions
        // (ancestor walks + forced-layout scroll reads) is pure waste.
        // Structural or mixed updates keep the preservation wrapper.
        if (isTelemetryOnlyUpdate(changed)) page.onUpdate?.(container, { store });
        else preserveScrollPositions(container, () => page.onUpdate?.(container, { store }));
      } catch { /* keep UI alive */ }
    }
  });

  window.addEventListener('hashchange', () => {
    renderSidebar();
    renderPage(currentPage());
    syncDockIndicator(true);
  });

  renderSidebar();
  renderPage(currentPage());
  syncDockIndicator(false);
  if (typeof ResizeObserver !== 'undefined') {
    new ResizeObserver(() => syncDockIndicator(false)).observe(document.getElementById('sidebar') as HTMLElement);
  }
  window.addEventListener('resize', () => syncDockIndicator(false));
  void document.fonts?.ready.then(() => syncDockIndicator(false));

  // Christmas snow (decorative): one fixed click-through canvas behind the
  // chrome. The season is re-evaluated on launch, visibility/focus regain and
  // at most once a minute while running; the button writes immediately.
  snowLayer = createSnowLayer();
  refreshSnowSeason();
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) refreshSnowSeason();
  });
  window.addEventListener('focus', refreshSnowSeason);
  window.setInterval(() => {
    if (!document.hidden) refreshSnowSeason();
  }, 60000);

  // --- boot sequence -------------------------------------------------------
  let health;
  try {
    health = await api.health();
  } catch (err) {
    store.set({ bootError: `Health check failed: ${err instanceof Error ? err.message : String(err)}` });
    toast('error', 'Health check failed', err instanceof Error ? err.message : String(err));
    return;
  }
  store.set({ health });

  // Changelog preview query gate (mock only, R7). Parsed only after health
  // resolves, and only in mock builds; in every other build the flag is
  // ignored entirely (no fetch, no write, no window).
  //
  // Exact preview entry points:
  // - Canonical, reachable today on BOTH hosts: launch mock, then
  //   Settings -> Maintenance & version -> "What's new" (settings.ts).
  //   Electron mock: `npm start -- --mock` (main.js: --mock flag).
  //   Tauri mock: `powershell -File ./scripts/run-tauri.ps1 -Mock`.
  // - Query entry: this parser accepts ?changelogPreview=<strict x.y.z> only
  //   when the host injects it into the renderer URL. Verified hosts do NOT
  //   inject it yet: Electron's loadFile query carries only theme/profileBoot
  //   (src/main/main.js createWindow) and Tauri loads renderer/index.html
  //   without a query (src-tauri/src/main.rs main window builder). Mirroring
  //   the profileBoot injection needs a host change outside this slice; until
  //   then the Settings button above is the canonical preview path.
  if (health.backend === 'mock') {
    try {
      const rawPreview = new URLSearchParams(window.location.search).get('changelogPreview');
      const parsedPreview = rawPreview ? parseStrictVersion(rawPreview) : null;
      if (parsedPreview && !(parsedPreview.major === 0 && parsedPreview.minor === 0 && parsedPreview.patch === 0)) {
        openChangelogPreview();
      }
    } catch { /* a malformed query never blocks boot */ }
  }

  // 1.0.1 Themes (M3): the persisted UI theme + the M4-D2 log-to-file
  // toggle ride the SAME profiles envelope read, hoisted right after health
  // so the theme applies EARLY (the first paint is already on the persisted
  // theme - no visible flash) and the boot-level telemetry subscription
  // below sees the log toggle in time. A read failure degrades to the
  // classic default + logging off (never blocks boot).
  let persistedTheme = DEFAULT_THEME;
  let changelogLastSeen: unknown;
  let navIntroSeenVersion: unknown;
  let changelogEnvelopeLoaded = false;
  try {
    const env = await api.profilesList();
    changelogLastSeen = env.settings.lastSeenChangelogVersion;
    navIntroSeenVersion = env.settings.navIntroSeenVersion;
    changelogEnvelopeLoaded = true;
    persistedTheme = isValidTheme(env.settings.theme) ? env.settings.theme : DEFAULT_THEME;
    setMonitorLogToFile(env.settings.monitorLogToFile === true);
    setMonitorLogMetrics(env.settings.monitorLogMetrics);
    setMonitorLogDir(env.settings.monitorLogDir);
  } catch {
    setMonitorLogToFile(false);
    setMonitorLogMetrics(undefined);
    setMonitorLogDir(undefined);
  }
  applyTheme(persistedTheme);

  // M2D: in mock mode fill the featureset dropdown (the mock-only IPC; real
  // mode has no channel - the catch keeps the dropdown hidden).
  if (health.backend === 'mock') {
    try {
      const fx = await api.mockListFeaturesets();
      store.set({ featuresets: fx.featuresets, featuresetId: fx.current });
    } catch { /* the dropdown stays hidden */ }
  }

  let devices;
  try {
    devices = await api.listDevices();
  } catch (err) {
    store.set({ bootError: `Device enumeration failed: ${err instanceof Error ? err.message : String(err)}` });
    toast('error', 'No devices', err instanceof Error ? err.message : String(err));
    // Boot ends here: no waiver branch will run, release the changelog queue.
    settleBootWaiver();
    return;
  }
  store.set({ devices, latestSamples: {} });

  // M151: the first unified inventory snapshot can be empty while the
  // deferred Windows controller/backend enrichment is still in flight. Keep
  // this state mutable until sysinfo + the follow-up listDevices call land;
  // only the final enriched snapshot decides whether null/no-device mode is
  // real. A synthetic OS-only row is still a selectable GPU.
  let noDevice = devices.length === 0;
  // M4-F: the focused device id. It is null only while the inventory is
  // empty or when no non-ambiguous automatic target can be proven.
  let deviceId: number | null = null;
  let focusUnavailable = false;
  let persistedDeviceId: number | null = null;
  let persistedDeviceKey: string | null = null;
  const resolveFocusedDevice = async (availableDevices: typeof devices): Promise<void> => {
    noDevice = availableDevices.length === 0;
    if (noDevice) {
      deviceId = null;
      focusUnavailable = false;
      store.set({ deviceId: null });
      return;
    }
    let preferredDeviceId: number | null = null;
    let preferredDeviceKey: string | null = null;
    try {
      const persisted = await api.deviceGet();
      persistedDeviceId = persisted.deviceId;
      persistedDeviceKey = persisted.deviceKey ?? null;
    } catch {
      persistedDeviceId = null;
      persistedDeviceKey = null;
    }
    try {
      const preferred = await api.devicePreferredGet();
      preferredDeviceId = preferred?.deviceId ?? null;
      preferredDeviceKey = preferred?.deviceKey ?? null;
    } catch {
      // The resolver still preserves a valid persisted dGPU and otherwise
      // falls back to the safe discrete-first inventory order.
    }
    deviceId = resolveBootDevice(
      availableDevices,
      persistedDeviceId,
      persistedDeviceKey,
      preferredDeviceId,
      preferredDeviceKey,
    );
    focusUnavailable = deviceId === null;
    store.set({ deviceId });
  };
  if (!noDevice) await resolveFocusedDevice(devices);

  // Every error toast offers "Copy diagnostics": version, platform, GPU,
  // startup state and the log tails, with the toast text at the top.
  setErrorDiagnosticsHandler(async ({ kind, title, message, detail }) => {
    const snapshot = await api.diagnosticsText();
    const header = `[${kind}] ${title}${message ? `: ${message}` : ''}`;
    const vfDiagnostic = lastVfDiagnostic();
    const vfText = vfDiagnostic
      ? `\n\nLast VF diagnostic:\n${JSON.stringify(vfDiagnostic).slice(0, 2048)}`
      : '';
    await api.clipboardCopyText(`${header}\n\n${snapshot}${vfText}${detail ? `\n\n${detail}` : ''}`);
  });

  // App version in the sidebar footer. Failure degrades to the 0.0.0
  // placeholder while keeping updater behavior available.
  let bootAppVersion: string | undefined;
  try {
    const v = await api.appVersion();
    bootAppVersion = v?.version ?? '0.0.0';
    store.set({ appVersion: bootAppVersion, buildCommit: normalizeBuildCommit(v?.commit) });
  } catch {
    bootAppVersion = '0.0.0';
    store.set({ appVersion: '0.0.0', buildCommit: 'unknown' });
  }
  updateSidebarVersion();

  // Startup navbar intro (classic only, detached): starts after first paint
  // and after the persisted theme + app version are known. The changelog
  // queue awaits it on the fetch path so the intro always comes first; the
  // boot sequence itself never awaits it.
  const navIntroDone: Promise<void> = changelogEnvelopeLoaded
    ? startNavIntro(bootAppVersion, navIntroSeenVersion, firstPaint)
    : Promise.resolve();

  // First-launch changelog (detached): only once the version + the profiles
  // envelope are in hand; the helper awaits first paint itself and swallows
  // every failure so GPU bootstrap/splash are never blocked.
  if (changelogEnvelopeLoaded) {
    void runBootChangelog({ current: bootAppVersion, lastSeen: changelogLastSeen }, firstPaint, navIntroDone);
  }


  // M4-E: the distribution kind (app:build-info IPC) - the Settings
  // start-with-Windows hint differentiates by it. Failure degrades to 'dev'.
  try {
    const b = await api.appBuildInfo();
    store.set({ buildKind: b?.kind ?? 'dev' });
  } catch {
    store.set({ buildKind: 'dev' });
  }

  // M4N (A.1): keep the boot result query out of the critical renderer boot
  // sequence. Native-only hosts wait for the detached apply worker to publish
  // a terminal report; Electron continues returning its legacy record.
  void api.bootApplyOutcome().then((o) => {
    if (!o) return;
    store.set({ lastApply: { ok: o.ok === true, at: o.at, detail: o.detail } });
    if (o.status === 'no-active-entries' || o.status === 'preflight-blocked'
      || o.status === 'store-failure' || o.status === 'inventory-failure'
      || o.status === 'partial' || o.status === 'failed') {
      toast('warn', 'Boot profile apply', o.detail);
    }
    // Contract B1 boot recovery: an unclean shutdown is never silent. The
    // restored case says what came back and offers the Tuning page; a kept
    // tuning says so; a failed restore is an error with the same action.
    const recovery = o.recovery ?? null;
    const openTuning = { label: 'Open Tuning', run: () => { window.location.hash = '#/tuning'; } };
    if (recovery?.kind === 'tuning-restored') {
      // Name ONLY the target the host reported; the response may restore the
      // last verified tuning or, on an older host, name no target at all.
      const target = recovery.target === 'stock'
        ? 'stock (driver defaults)'
        : recovery.target === 'lkg'
          ? 'your last verified tuning'
          : null;
      toast('warn', 'Tuning restored at startup',
        'The previous session ended unexpectedly. '
        + (target ? 'Tuning was reset to ' + target : 'The saved tuning was restored')
        + (recovery.detail ? ' (' + recovery.detail + ')' : '') + '. '
        + 'Open Tuning to reapply a profile or reset the controls.',
        openTuning);
    } else if (recovery?.kind === 'none' && recovery.unclean === true) {
      // No verification field is published, so the copy claims none.
      toast('info', 'Tuning left as-is',
        'Your saved tuning was left as-is after the previous session ended unexpectedly. '
        + 'Open Tuning to check or reset it.');
    } else if (recovery?.kind === 'failed') {
      toast('error', 'Tuning recovery failed',
        (recovery.detail || 'The previous session ended unexpectedly and the saved tuning could not be restored.')
        + ' Open Tuning to reset the controls manually.',
        openTuning);
    }
  }).catch(() => {
    // Degraded: keep the renderer boot sequence alive without a report.
  });

  // Display-driver registry date (M2b-B, read-only): a lookup failure
  // degrades to null and the dashboard card shows the driver version alone.
  try {
    const info = await api.driverInfo();
    store.set({ driverDate: info?.driverDate ?? null });
  } catch {
    store.set({ driverDate: null });
  }

  // M4-D: the system info (dashboard CPU & memory card + the real-GPU
  // VRAM source). Fire-and-forget semantics: a failure degrades to null and
  // the card renders '-' rows; when the payload lands AFTER the first render
  // the dashboard sig (sysinfo slot) triggers the re-render.
  // M17p: the boot order is PINNED - sysinfo:get runs BEFORE
  // get-capabilities (below): the caps' deviceName comes from the
  // main-side in-place re-enrichment of the device array (setVramBytesOf
  // at the sysinfo landing), so firing get-capabilities first would read
  // the plain pre-enrichment names.
  // M17p: the devices re-fetch + ONE combined set - the window now opens
  // BEFORE the sysinfo query lands, so the boot enumeration above (~3 s
  // earlier) saw PLAIN device names. Re-fetch listDevices now that the CIM
  // payload landed and set BOTH in ONE store.set - a single set re-renders
  // once, no plain-name flicker. The no-Intel path is guarded: the
  // re-fetch there may now be the enriched inventory. If a non-empty first
  // snapshot is followed by a transient empty response, retain the known
  // inventory; an initially empty snapshot is allowed to recover to a
  // non-empty late result.
  let info = null;
  try {
    info = await api.sysinfo();
  } catch {
    info = null;
  }
  let freshDevices = devices;
  try {
    const candidateDevices = await api.listDevices();
    if (devices.length === 0 || candidateDevices.length > 0) freshDevices = candidateDevices;
  } catch {
    // keep the boot enumeration - the devices slot must never regress on a
    // transient re-fetch failure
  }
  // The ReBAR verdict arrives with sysinfo, not with every inventory host:
  // the native host's list-devices rows carry no osController at all. Join
  // the verdict onto the inventory by stable identity so the pill reflects
  // the driver/OS answer the sysinfo read already proved.
  freshDevices = mergeRebarByStableIdentity(freshDevices, info?.videoControllers ?? null);
  store.set({ sysinfo: info ?? null, devices: freshDevices, latestSamples: {} });
  // Once after boot, collect any late driver or Windows resource evidence.
  // Even a disabled driver result can be superseded by a valid active
  // Windows result; this is a single timer, not a recurring poll.
  if (info?.videoControllers?.length) {
    window.setTimeout(() => { void (async () => {
      try {
        const refreshed = await api.sysinfo();
        const current = store.get();
        if (!refreshed || JSON.stringify(refreshed.videoControllers) === JSON.stringify(current.sysinfo?.videoControllers)) return;
        // This late read exists only to join the asynchronous ReBAR verdict.
        // Do NOT replace the inventory here: a refreshed list can reassign
        // numeric session ids and silently retarget the focused GPU. Boot and
        // explicit selection are the only places that re-enumerate.
        const nextDevices = mergeRebarByStableIdentity(current.devices, refreshed.videoControllers);
        const selected = nextDevices.find((device) => device.id === current.deviceId) ?? null;
        store.set({
          sysinfo: refreshed,
          devices: nextDevices,
          osGpu: nextDevices.length === 0 ? primaryVideoController(refreshed) : selected?.osController ?? null,
        });
      } catch { /* unknown remains unknown when the delayed probe fails */ }
    })(); }, 6500);
  }
  noDevice = freshDevices.length === 0;
  if (!noDevice) {
    // M151: the first inventory paint may precede the Windows controller
    // snapshot. Re-resolve after that enrichment so a display-driving dGPU
    // discovered late still becomes the focused adapter before caps/state and
    // telemetry are started. This also recovers from an initially empty list.
    try {
      await resolveFocusedDevice(freshDevices);
    } catch {
      // Keep the first safe selection when the late preference probe fails.
    }
  }
  // Intel LE startup RGB profile: dispatched ONCE against the SETTLED
  // inventory (post-recovery freshDevices), detached fire-and-forget;
  // never blocks paint, page render never sends. An initially empty
  // first snapshot can still recover to an LE board above.
  void applyStartupRgbProfile(freshDevices);
  // 1.0.1 no-Intel round: the OS GPU - the sysinfo PRIMARY non-basic video
  // controller (mirror matchVideoController's pick for a model-less device
  // name; pure helper). Set on the no-Intel path only (the Intel path
  // renders the IGCL device list instead). Lands in the SAME store.set as
  // the noIntel flag below so the dashboard GPU card re-renders once.
  const selectedAfterSysinfo = store.get().devices.find((d) => d.id === deviceId) ?? null;
  const osGpu = noDevice
    ? primaryVideoController(store.get().sysinfo)
    : selectedAfterSysinfo?.osController ?? null;

  // M3-A: the registry-hacks catalog (Tweaks page, read-side). Read-only
  // reg queries; a failure degrades to an empty catalog so the page can
  // render the error note. The IGS service probe is no longer surfaced as a
  // status item (igs-service.js stays for diagnostics + elevation helpers).
  try {
    const catalog = await api.registryCatalog();
    store.set({ catalog: catalog ?? { entries: [], states: [] } });
  } catch {
    store.set({ catalog: { entries: [], states: [] } });
  }

  // M2C-C elevation state (cached koffi probe - never spawns). Failure
  // degrades to not-elevated + no worker (the UI then behaves as a plain
  // elevated-in-process app - the apply either works or fails honestly).
  try {
    const e = await api.appElevated();
    store.set({ elevated: e?.elevated === true, workerApply: e?.workerApply === true });
  } catch {
    store.set({ elevated: false, workerApply: false });
  }

  // M3-C-E: the persisted OC mode (stock|advanced). Failure degrades to the
  // safe default ('stock' - main keeps its own default; the toggle re-syncs).
  try {
    // The mode is owned by the focused physical GPU. Reading the legacy
    // process-wide value here can resurrect another card's mode after boot.
    const m = await api.ocModeGet(deviceId);
    store.set({ ocMode: m?.ocMode === 'advanced' ? 'advanced' : 'stock' });
  } catch {
    store.set({ ocMode: 'stock' });
  }

  // 1.0.1 no-Intel round: caps/state are SKIPPED on the no-device path
  // (they stay null - there is no IGCL device to read, and the waiver prompt +
  // the OC surface must never render). An all-ambiguous inventory also stays
  // un-focused rather than binding by ordinal. The focused path reads them in
  // the boot sequence below.

  // M4-F (M5): the caps/state read, the OC waiver prompt and the telemetry
  // start are one sequence, and it runs AFTER the boot telemetry subscription
  // below. A caps read failure is recorded, never fatal: the generic telemetry
  // lane (CPU clock, D3DKMT VRAM/utilization, ADL/NVML) and the dashboard do
  // not depend on the tuning surface (see bootFocusedDevice).

  // M4-D2 (§10): the Monitoring "Log to file" + the 1.0.1 theme are read
  // ONCE at boot from the hoisted profiles envelope (right after health -
  // M3); the Settings/Monitoring pages update the shared state after their
  // saves.

  // M4-F (M5): the boot-level telemetry subscription is registered OUTSIDE
  // the telemetryStart try - a later switch's telemetryStart must ALWAYS
  // push (the handler is session-global, never tied to one device's start
  // success).
  // M4-D2 (§10): the log send lives in this BOOT-LEVEL subscription -
  // logging continues across page navigation. On EVERY pushed sample, when
  // the Log-to-file toggle is on, append the sample + the best-effort fps
  // (the module-level latest FPS the Monitoring page's poll updates; the
  // sample's own fields make up the rest). Same tick cadence as the
  // telemetry push - NO extra timers. The append result carries the log
  // file path - the append result is best-effort only (nothing displays the
  // path; the Settings card shows the persisted toggle state).
  // 1.0.1 no-Intel round (S1): registered on BOTH boot paths - the
  // no-device telemetry push (telemetry-start null mode) rides the SAME
  // subscription, so log-file logging works for free there.
  const acceptTelemetrySample = (sample: TelemetrySample): void => {
    const live = store.get();
    const sampleKeys = [sample.deviceKey, ...(Array.isArray(sample.deviceKeys) ? sample.deviceKeys : [])]
      .filter((key): key is string => typeof key === 'string' && key.trim().length > 0);
    const matches = live.devices.filter((device) => {
      if (device.identityAmbiguous === true) return false;
      const deviceKeys = [device.deviceKey, ...(Array.isArray(device.deviceKeys) ? device.deviceKeys : []), deviceHardwareKey(device)]
        .filter((key): key is string => typeof key === 'string' && key.trim().length > 0);
      return sampleKeys.some((key) => deviceKeys.includes(key));
    });
    const target = matches.length === 1
      ? matches[0]
      : sampleKeys.length === 0 && Number.isInteger(sample.deviceId)
        ? live.devices.find((device) => device.id === sample.deviceId && device.identityAmbiguous !== true) ?? null
        : null;
    const isSystemSample = target === null
      && (sample.deviceId === undefined || sample.deviceId === null)
      && live.deviceId === null;
    if (!target && !isSystemSample) return;

    if (isSystemSample) {
      store.set({ latestSample: sample });
    } else if (target) {
      store.set({
        latestSamples: {
          ...live.latestSamples,
          [target.deviceKey ?? deviceHardwareKey(target)]: sample,
        },
        ...(target.id === live.deviceId ? { latestSample: sample } : {}),
      });
    }
    if (getMonitorLogToFile()) {
      void api.monitorLogAppend(filterMonitorLogSample({
        ...sample,
        ...getLatestFpsSample(),
        memoryCapacityBytes: live.sysinfo?.ram.totalBytes ?? null,
      }) as unknown as TelemetrySample & { fps?: number | null })
        .then((result) => {
          if (result?.file) {
            setLastMonitorLogFile(result.file);
            const node = document.querySelector<HTMLElement>('[data-monitor-log-path]');
            if (node) { node.textContent = result.file; node.title = result.file; }
          }
        })
        .catch(() => { /* a failed append never breaks the UI */ });
    }
  };
  api.onTelemetrySample(acceptTelemetrySample);
  // A rebuilt view after a WebView2 process death must explain itself: the
  // tuning panel closed because the GPU/renderer process restarted, and the
  // journal recovery says whether the pre-sweep settings came back.
  // (The render-process-restarted handler is registered at module level below
  // the imports so it is listening before renderer_ready can flush.)

  // A GPU-process exit / unresponsive renderer can leave the window up while
  // the active Stability window is failed as `driver-fault`. The host has
  // already attached the evidence to the run; this is the human notice.
  api.onRenderProcessFailed?.((payload) => {
    const kind = payload?.kind ?? 'process';
    if (payload?.fatal === true) return;
    if (!/gpu-process-exited|render-process-unresponsive/.test(kind)) return;
    toast('warn', 'WebView2 process fault',
      kind + ' was reported. An active stability window is failed as a driver fault and stepped back.');
  });

  api.onStabilityStatus((status) => {
    if (!status) return;
    store.set({ stabilityRun: status });
    if (status.state === 'completed') {
      void api.stabilityReportsList().then((reports) => store.set({ stabilityReports: reports ?? [] })).catch(() => {});
    }
  });
  void api.stabilityReportLatest().then((report) => {
    if (report) store.set({ stabilityReports: [report] });
  }).catch(() => {});

  // M16-F1 (D2): the tray "Apply active profile" runs ENTIRELY in main -
  // this subscription receives the pushed post-apply read-back
  // (device:state-updated) and refreshes the store `state` slot so the
  // dashboard OC status row (derived from the live read-back) flips in
  // place after a tray apply - "an apply from ANY path refreshes the store
  // state" (the documented M16 refresh contract). Guarded like the other
  // pushed paths: only a NON-NULL state for the CURRENT device replaces
  // the slot (the tray apply targets the persisted/selected device - a
  // mismatch must never clobber the live view).
  api.onStateUpdated((payload) => {
    if (!payload?.state) return;
    const live = store.get();
    if (live.deviceId === payload.deviceId) store.set({ state: payload.state });
  });

  if (noDevice) {
    // 1.0.1 no-Intel round: the no-device telemetry mode -
    // telemetryStart(null) pushes sys-stats-ONLY samples (t: Date.now() +
    // cpuUtilPct/cpuTempC/cpuFreqMhz/gpuMemUsedBytes - all OS-level, they
    // work on any GPU); the monitoring CPU/GPU-mem tiles go live, the GPU
    // device tiles honestly stay '-'.
    try {
      await api.telemetryStart(null);
    } catch (err) {
      toast('warn', 'Telemetry unavailable', err instanceof Error ? err.message : String(err));
    }
    await configureDashboardTelemetry(null, []);
    // M17d (round-1 S2): the vendor-lane static info (the no-Intel
    // dashboard VRAM/Compute rows' source - { vramBytes, computeCores }:
    // the NVML total + core count; honest nulls when the lane has no
    // source). Fire-and-forget like sysinfo: a failure degrades to null and
    // the rows render the honest fallback; a late landing re-renders the
    // GPU card via the dashboard sig (the vendorInfo slot).
    try {
      const info = await api.vendorInfo();
      store.set({ vendorInfo: info ?? null });
    } catch {
      store.set({ vendorInfo: null });
    }
    // S1: the noIntel store flag lands AFTER the null-mode start (and in
    // the same set as osGpu so the dashboard GPU card re-renders once).
    store.set({ noIntel: true, osGpu });
    // No caps read on this path, so no boot waiver branch will ever run:
    // settle the changelog queue signal here.
    settleBootWaiver();
    console.log('[renderer] boot complete - no Intel GPU');
    pb('boot-complete');
  } else if (focusUnavailable || deviceId === null) {
    // No safe automatic target exists. Keep CPU/OS telemetry available while
    // leaving the GPU-scoped dashboard fields honest instead of selecting an
    // ambiguous row by enumeration order.
    try { await api.telemetryStart(null); } catch { /* OS telemetry is best effort */ }
    await configureDashboardTelemetry(null, []);
    store.set({ noIntel: false, osGpu: null, vendorInfo: null });
    settleBootWaiver();
    console.log('[renderer] boot complete - no safe automatic GPU focus');
    pb('boot-complete');
  } else {
    pb('pre-caps');
    let onCapsRan = false;
    const bootDevice = await bootFocusedDevice({
      deviceId: deviceId as number,
      devices: store.get().devices,
      api,
      configureTelemetry: async (id, devices) => { await configureDashboardTelemetry(id, devices); },
      acceptSample: acceptTelemetrySample,
      onCaps: (caps, state) => {
        onCapsRan = true;
        const live = store.get();
        const waiverDevice = live.devices.find((device) => device.id === deviceId);
        const liveDevice = live.devices.find((device) => device.id === deviceId);
        const currentTarget = live.deviceId === deviceId && !!waiverDevice?.deviceKey
          && liveDevice?.deviceKey === waiverDevice.deviceKey && caps.deviceKey === waiverDevice.deviceKey;
        if (currentTarget) store.set({ caps, state });
        pb('post-caps');
        // M4-B: the OC waiver prompt shows at EVERY startup while the waiver
        // is NOT accepted ("please prompt it when the Program opens").
        // M4-D (PERMANENT acceptance): a PERSISTED acceptance is the user's
        // permanent consent - the boot prompt is SKIPPED entirely then (the
        // accepted-state reminder dialog is REMOVED; the dashboard health row
        // remains the status display). The driver-side waiver state cannot be
        // probed from the renderer (IGCL exposes only ctlOverclockWaiverSet -
        // no getter), so the dialog at open is the only reliable visibility
        // for never-accepted sessions. NON-BLOCKING: the boot sequence
        // continues; a declined prompt must not break it. Accept patches the
        // store caps so the dashboard GPU Health card row flips to Accepted in
        // place.
        // M17 (B50-class): OC-locked devices (overclockingSupported === false)
        // and non-Intel adapters (the synthetic unsupported-vendor document)
        // have NO waiver - the driver would refuse the write. The prompt is
        // skipped entirely there.
        if (currentTarget && caps.waiverAccepted !== true && caps.overclockingSupported !== false
          && waiverDevice?.deviceKey && caps.deviceKey === waiverDevice.deviceKey
          && store.get().deviceId === deviceId
          && store.get().devices.find((device) => device.id === deviceId)?.deviceKey === waiverDevice.deviceKey) {
          bootWaiverShown = true;
          void (async () => {
            try {
              const decision = await promptWaiverAtBoot(deviceId as number, caps.deviceName || 'this GPU', waiverDevice);
              if (decision !== 'accepted') return;
              const after = store.get();
              if (after.deviceId === deviceId && after.devices.find((device) => device.id === deviceId)?.deviceKey === waiverDevice.deviceKey
                && after.caps && after.caps.deviceKey === waiverDevice.deviceKey && after.caps.waiverAccepted !== true) {
                store.set({ caps: { ...after.caps, waiverAccepted: true } });
              }
            } catch {
              // promptWaiverAtBoot surfaces its own save errors; the queue
              // signal must still settle so the changelog is never stranded.
            } finally {
              settleBootWaiver();
            }
          })();
        } else {
          // Waiver already accepted / not required / stale target: the boot
          // waiver branch completed vacuously - release the queue now.
          settleBootWaiver();
        }
      },
      onBootError: (message) => {
        store.set({ bootError: `Could not read device state: ${message}` });
        toast('error', 'Device state failed', message);
      },
      onTelemetryError: (message) => toast('warn', 'Telemetry unavailable', message),
    });
    // Caps read failed before onCaps ran: no waiver branch will run.
    if (!onCapsRan) settleBootWaiver();
    const selected = store.get().devices.find((d) => d.id === deviceId) ?? null;
    // M30: `noIntel` is the machine-level empty-inventory mode, not a
    // selected-device capability. An OS-only AMD/NVIDIA row beside an IGCL
    // adapter remains a normal selected GPU with unsupported controls.
    store.set({ noIntel: false, osGpu: selected?.osController ?? null, vendorInfo: bootDevice.vendorInfo });
    console.log(`[renderer] boot complete - device ${deviceId}${health?.backend === 'mock' ? ' (mock)' : ''}`);
    pb('boot-complete');
  }
}

void boot().finally(() => {
  mainBootComplete = true;
  const queuedKey = queuedDeviceSelectionKey;
  queuedDeviceSelectionKey = null;
  if (queuedKey !== null) requestDeviceSelection(queuedKey);
});
