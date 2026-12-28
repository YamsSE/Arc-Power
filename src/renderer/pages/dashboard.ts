// Arc Power - Dashboard: live GPU telemetry, GPU artwork, CPU and memory
// details, and a compact GPU information panel with the installed driver
// version and ReBAR status.
//
// The page re-renders fully only when a status slot changes (boot probe,
// boot errors); telemetry ticks refresh the live cards in place - no
// per-tick DOM churn (the decision lives in pure/status.ts::
// dashboardNeedsFullRender, unit-tested).

import { el, clear, svgEl } from '../dom.ts';
import type { AppState, Page, PageContext } from '../router.ts';
import { dashboardNeedsFullRender } from '../pure/status.ts';
import type { DashboardSig } from '../pure/status.ts';
import { buildDeviceSelect } from '../components/device-select.ts';
import { pageHero, gpuFocusSide } from '../components/page-hero.ts';
import { decodeDriverVersion, shaderUnits } from '../pure/driver.ts';
import { cpuCardRows, cpuClockDisplay, isRealGpuController, rebarState, vramRowValue } from '../pure/sysinfo.ts';
import { formatGpuMemoryGb } from '../pure/gpu-memory.ts';
import { cpuIconKeyOf, cpuIconPath, gpuIconKeyOf, gpuIconPath } from '../pure/hardware-icons.ts';
import { deviceHardwareKey } from '../pure/device.ts';
import { dashboardGpuBadgeCount, dashboardGpuClocksText, dashboardGpuOrder, gpuSectionLabel } from '../pure/dashboard.ts';
import { amdComputeUnitsForDashboardDevice } from '../pure/dashboard-vendor-info.ts';
import { dashboardGpuDisplayName, dashboardRetailAssetPath } from '../pure/dashboard-retail-assets.ts';
import { gpuDisplayName } from '../pure/gpu-display-name.ts';
import { createIntelDriverCheckLoader, watchIntelDriverCheck, intelDriverKind, newerIntelRelease, type IntelDriverKind, type IntelDriverUpdateCheck } from '../pure/intel-driver-updates.ts';
import { confirmIntelDriverInstall, showIntelDriverUpdateDialog } from '../components/intel-driver-update-dialog.ts';
import { aibOf, aibOfPnpDeviceId } from '../pure/aib.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import type { GameCatalogEntry, GameSession, TelemetrySample } from '../types.ts';
import { formatSessionEnded, formatSessionSummary, resolveSessionGame, selectLastSession } from '../pure/game-session.ts';
import { gameArtworkModel } from '../pure/game-artwork.ts';
import { TELEMETRY_HISTORY_POINTS, TELEMETRY_PULSE_COLORS } from '../pure/telemetry-visuals.ts';
import { dashboardSharedStartIndex, dashboardSparklinePaths, dashboardTelemetryPointAt } from '../pure/dashboard-telemetry-graph.ts';
import type { DashboardSparklineSummary } from '../pure/dashboard-telemetry-graph.ts';
import { rgbIconVisibleFor } from '../pure/rgb-support.ts';
import { formatPcieLink, pcieLinkLookupForIdentity, pcieLinkTooltip, pcieUnknownText, type PcieLookup } from '../pure/pcie-link.ts';
import { PcieCheckState, formatPcieCheckReply, invalidPcieCheckView, pcieCheckEligible, type PcieCheckDeviceSource, type PcieCheckView } from '../pure/pcie-check.ts';

/** M4-D2 (§6): the "Cores / clock" bundled row's LIVE half - the current
 *  CPU frequency from the telemetry tick, ALWAYS in GHz with 1 decimal
 *  (" @ 4.3 GHz" joins the static cores/threads
 *  half); a null/non-finite/<= 0 sample -> honest '-' (never a fake number,
 *  matching the Monitoring tile's ghzFreq contract). */
function liveFreqRowText(sample: TelemetrySample | null, baseMhz: number | null | undefined): string {
  const clock = cpuClockDisplay(sample?.cpuFreqMhz, baseMhz, sample?.cpuFreqSource);
  return ` @ ${clock.value} ${clock.unit}`;
}

/** M17c: the Board Partner row value - '<AIB vendor> (<model>)' from the
 *  caps AIB fields; unknown (both null) -> '-' (the honest grey). */
function boardPartnerText(caps: { aibVendor?: string | null; aibModel?: string | null } | null | undefined): string {
  const vendor = caps?.aibVendor;
  if (!vendor) return '-';
  const model = caps?.aibModel;
  return model ? `${vendor} (${model})` : vendor;
}

function statValue(v: number | null | undefined, decimals = 0): string {
  return v === undefined || v === null || !Number.isFinite(v) ? '-' : decimals > 0 ? v.toFixed(decimals) : String(Math.round(v));
}

type DashboardPulseId = 'gpu-util' | 'temperature' | 'power' | 'vram';

const DASHBOARD_PULSE: Array<{ id: DashboardPulseId; label: string; unit: string; color: string }> = [
  { id: 'gpu-util', label: 'GPU utilization', unit: '%', color: TELEMETRY_PULSE_COLORS.utilization },
  { id: 'temperature', label: 'GPU temperature', unit: '°C', color: TELEMETRY_PULSE_COLORS.temperature },
  { id: 'power', label: 'GPU power', unit: 'W', color: TELEMETRY_PULSE_COLORS.power },
  { id: 'vram', label: 'VRAM in use', unit: 'GiB', color: TELEMETRY_PULSE_COLORS.memory },
];

const DASHBOARD_HISTORY_LIMIT = TELEMETRY_HISTORY_POINTS;
const intelDriverNoticeNodes = new Map<string, { row: HTMLElement; content: HTMLElement; kind: IntelDriverKind; installed: string; release?: import('../pure/intel-driver-updates.ts').IntelDriverRelease; downloaded: boolean; confirming: boolean; installing: boolean }>();
const intelDriverNoticeStops: Array<() => void> = [];
function clearIntelDriverNotices(): void {
  for (const stop of intelDriverNoticeStops.splice(0)) stop();
  intelDriverNoticeNodes.clear();
}
const loadIntelDriverCheck = createIntelDriverCheckLoader(() => api.intelDriverUpdateCheck());

const PCIE_CHECK_LABEL = 'Check PCIe link with the Intel driver (one-time read)';
const PCIE_CHECK_LOADING = 'Checking PCIe link with the Intel driver…';
const pcieCheckState = new PcieCheckState();
let pcieCheckContainer: HTMLElement | null = null;
let pcieCheckContext: PageContext | null = null;

function pcieCheckKey(device: PcieCheckDeviceSource | null | undefined): string | null {
  return typeof device?.deviceKey === 'string' && device.deviceKey ? device.deviceKey : null;
}

function pcieCheckCurrentDevice(ctx: PageContext, key: string): PcieCheckDeviceSource | null {
  const state = ctx.store.get();
  const device = state.devices.find((entry) => entry.deviceKey === key);
  if (device) return device;
  const osGpu = state.osGpu as PcieCheckDeviceSource | null;
  return osGpu && osGpu.deviceKey === key ? osGpu : null;
}

function pcieCheckNodes(container: HTMLElement, key: string): {
  launches: HTMLElement[]; rows: HTMLElement[]; results: HTMLElement[]; dismisses: HTMLElement[]; statuses: HTMLElement[];
} {
  const match = (selector: string, field: string): HTMLElement[] =>
    [...container.querySelectorAll<HTMLElement>(selector)]
      .filter((node) => (node.dataset as Record<string, string | undefined>)[field] === key);
  return {
    launches: match('[data-pcie-check-launch]', 'pcieCheckLaunch'),
    rows: match('[data-pcie-check-row]', 'pcieCheckRow'),
    results: match('[data-pcie-check-result]', 'pcieCheckResult'),
    dismisses: match('[data-pcie-check-dismiss]', 'pcieCheckDismiss'),
    statuses: match('[data-pcie-check-status]', 'pcieCheckStatus'),
  };
}

function dismissPcieCheck(key: string): void {
  pcieCheckState.dismiss(key);
  refreshPcieCheckDom(key);
  const container = pcieCheckContainer;
  if (!container) return;
  pcieCheckNodes(container, key).launches[0]?.focus();
}

function buildPcieCheckView(view: PcieCheckView): HTMLElement[] {
  const primary = el('p', { class: 'pcie-check-primary' }, [
    el('span', { text: view.primaryBefore }),
    ...(view.linkText ? [el('span', { class: 'pcie-check-link', text: view.linkText })] : []),
    ...(view.primaryAfter ? [el('span', { text: view.primaryAfter })] : []),
  ]);
  const detail = el('p', { class: 'pcie-check-detail', text: view.detail });
  return [primary, detail];
}

function applyPcieCheckDom(container: HTMLElement, key: string): void {
  const entry = pcieCheckState.get(key);
  const nodes = pcieCheckNodes(container, key);
  const loading = entry?.phase === 'loading';
  for (const launch of nodes.launches) {
    if (loading) launch.setAttribute('aria-disabled', 'true');
    else launch.removeAttribute('aria-disabled');
    launch.classList.toggle('is-loading', loading);
  }
  for (const status of nodes.statuses) {
    status.textContent = '';
    status.removeAttribute('aria-busy');
  }
  for (const result of nodes.results) result.replaceChildren();
  for (const dismiss of nodes.dismisses) dismiss.hidden = true;
  for (const row of nodes.rows) row.hidden = !entry;
  if (!entry) return;
  if (entry.phase === 'loading') {
    for (const result of nodes.results) {
      result.replaceChildren(
        el('span', { class: 'pcie-check-spinner', 'aria-hidden': 'true' }),
        el('span', { text: PCIE_CHECK_LOADING }),
      );
    }
    for (const status of nodes.statuses) {
      status.textContent = PCIE_CHECK_LOADING;
      status.setAttribute('aria-busy', 'true');
    }
    return;
  }
  const view = entry.invalid || !entry.reply
    ? invalidPcieCheckView(entry.reply?.source === 'mock' ? 'mock' : 'sysman')
    : formatPcieCheckReply(entry.reply);
  for (const result of nodes.results) result.replaceChildren(...buildPcieCheckView(view));
  for (const dismiss of nodes.dismisses) dismiss.hidden = false;
  for (const status of nodes.statuses) status.textContent = view.announcement;
}

function refreshPcieCheckDom(onlyKey?: string): void {
  const container = pcieCheckContainer;
  if (!container) return;
  const keys = new Set<string>();
  for (const node of container.querySelectorAll<HTMLElement>('[data-pcie-check-launch]')) {
    const key = node.dataset.pcieCheckLaunch;
    if (key) keys.add(key);
  }
  for (const key of keys) {
    if (onlyKey && key !== onlyKey) continue;
    applyPcieCheckDom(container, key);
  }
}

async function runPcieCheck(device: PcieCheckDeviceSource): Promise<void> {
  const key = pcieCheckKey(device);
  if (!key) return;
  // A second activation while loading is a handler no-op; the button stays
  // focusable with aria-disabled and never uses the disabled attribute.
  if (pcieCheckState.get(key)?.phase === 'loading') return;
  const request = pcieCheckState.begin(device);
  if (!request) return;
  refreshPcieCheckDom(key);
  try {
    const reply = await api.pcieCheckLink(request);
    const current = pcieCheckContext ? pcieCheckCurrentDevice(pcieCheckContext, key) : null;
    const outcome = pcieCheckState.apply(reply, current);
    if (outcome.outcome === 'applied' || outcome.outcome === 'invalid' || outcome.outcome === 'stale') {
      refreshPcieCheckDom(key);
    }
  } catch {
    if (pcieCheckState.fail(key, request.generation)) refreshPcieCheckDom(key);
  }
}

function pcieCheckLaunch(device: PcieCheckDeviceSource | null | undefined): HTMLElement[] {
  if (!pcieCheckEligible(device)) return [];
  const eligible = device as PcieCheckDeviceSource;
  const key = pcieCheckKey(eligible);
  if (!key) return [];
  const icon = svgEl('svg', {
    viewBox: '0 0 24 24', width: 15, height: 15, fill: 'none', stroke: 'currentColor',
    'stroke-width': 1.8, 'stroke-linecap': 'round', 'stroke-linejoin': 'round',
    'aria-hidden': 'true', focusable: 'false',
  });
  icon.append(svgEl('path', { d: 'M9 3h6a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z' }));
  icon.append(svgEl('path', { d: 'M9 8h6M9 12h6M9 16h3' }));
  const button = el('button', {
    class: 'pcie-check-launch', type: 'button', title: PCIE_CHECK_LABEL,
    'aria-label': PCIE_CHECK_LABEL, dataset: { pcieCheckLaunch: key },
    onClick: (event: Event) => { event.stopPropagation(); void runPcieCheck(eligible); },
    onKeydown: (event: Event) => {
      if ((event as KeyboardEvent).key !== 'Escape') return;
      if (pcieCheckState.get(key)?.phase !== 'result') return;
      event.preventDefault();
      dismissPcieCheck(key);
    },
  }, [icon]);
  return [button];
}

function pcieCheckStatusRegion(device: PcieCheckDeviceSource): HTMLElement {
  const key = pcieCheckKey(device) ?? '';
  return el('div', {
    class: 'sr-only pcie-check-status', role: 'status', 'aria-live': 'polite', 'aria-atomic': 'true',
    dataset: { pcieCheckStatus: key },
  });
}

function pcieCheckResultRow(device: PcieCheckDeviceSource): HTMLElement {
  const key = pcieCheckKey(device) ?? '';
  const result = el('div', { class: 'pcie-check-result', dataset: { pcieCheckResult: key } });
  const dismiss = el('button', {
    class: 'pcie-check-dismiss', type: 'button', text: 'Dismiss',
    'aria-label': 'Dismiss PCIe link result', hidden: true, dataset: { pcieCheckDismiss: key },
    onClick: (event: Event) => { event.stopPropagation(); dismissPcieCheck(key); },
  });
  const row = el('div', { class: 'pcie-check-row', hidden: true, dataset: { pcieCheckRow: key } }, [result, dismiss]);
  row.addEventListener('keydown', (event) => {
    if ((event as KeyboardEvent).key !== 'Escape') return;
    event.preventDefault();
    dismissPcieCheck(key);
  });
  return row;
}

function pcieCheckSupplement(device: PcieCheckDeviceSource | null | undefined): HTMLElement[] {
  if (!pcieCheckEligible(device)) return [];
  const eligible = device as PcieCheckDeviceSource;
  return [pcieCheckStatusRegion(eligible), pcieCheckResultRow(eligible)];
}

type IntelDownloadStatus = { downloaded: boolean; sizeBytes: number | null };
type IntelDashboardApi = {
  intelDriverDownloadStatus(kind: IntelDriverKind, version: string): Promise<IntelDownloadStatus>;
  intelDriverInstall(kind: IntelDriverKind, version: string): Promise<{ launched: true }>;
};
const intelDashboardApi = api as typeof api & IntelDashboardApi;

export function intelDriverNoticeAction(downloaded: boolean): string {
  return downloaded ? 'Install new Driver now' : 'New Driver Version Available';
}

export async function confirmIntelDriverInstallTransition(
  entry: { downloaded: boolean; confirming: boolean; installing: boolean },
  isCurrent: () => boolean,
  confirm: () => Promise<boolean>,
  install: () => void,
  render: () => void,
): Promise<boolean> {
  if (!entry.downloaded || entry.confirming || entry.installing) return false;
  entry.confirming = true;
  render();
  const confirmed = await confirm();
  entry.confirming = false;
  if (!confirmed || !isCurrent()) {
    render();
    return false;
  }
  entry.installing = true;
  render();
  install();
  return true;
}

function renderIntelDriverAction(key: string): void {
  const entry = intelDriverNoticeNodes.get(key);
  const release = entry?.release;
  if (!entry || !release || !entry.row.isConnected) return;
  const action = intelDriverNoticeAction(entry.downloaded);
  entry.content.replaceChildren(el('span', { class: 'intel-driver-update-notice' }, [
    el('span', { class: 'intel-driver-update-versions', text: `${entry.installed} → ${release.version}` }),
    el('button', {
      class: 'btn intel-driver-update-button', type: 'button', text: action,
      'aria-label': `${action}; Intel driver version ${release.version}`,
      disabled: entry.confirming || entry.installing,
      onClick: async () => {
        if (!entry.downloaded) {
          showIntelDriverUpdateDialog(entry.kind, entry.installed, release, false, () => {
            for (const [noticeKey, notice] of intelDriverNoticeNodes) {
              if (notice.kind !== entry.kind || notice.release?.version !== release.version) continue;
              notice.downloaded = true;
              renderIntelDriverAction(noticeKey);
            }
          });
          return;
        }
        await confirmIntelDriverInstallTransition(
          entry,
          () => intelDriverNoticeNodes.get(key) === entry && entry.row.isConnected && entry.release === release,
          confirmIntelDriverInstall,
          () => {
            void intelDashboardApi.intelDriverInstall(entry.kind, release.version).then(() => {
              entry.installing = false;
              renderIntelDriverAction(key);
            }).catch(() => {
              entry.installing = false;
              void intelDashboardApi.intelDriverDownloadStatus(entry.kind, release.version).then((status) => {
                if (intelDriverNoticeNodes.get(key) !== entry || entry.release !== release || !entry.row.isConnected) return;
                entry.downloaded = status.downloaded;
                renderIntelDriverAction(key);
              }).catch(() => undefined);
              toast('error', 'Intel driver installer failed', 'Could not launch the interactive installer. Your PC has not been changed. Please try again.');
              renderIntelDriverAction(key);
            });
          },
          () => renderIntelDriverAction(key),
        );
      },
    }),
  ]));
}

function renderIntelDriverNotice(key: string, check: IntelDriverUpdateCheck): void {
  const entry = intelDriverNoticeNodes.get(key);
  if (!entry || !entry.row.isConnected) return;
  const release = newerIntelRelease(entry.kind, entry.installed, check);
  if (!release) return;
  entry.release = release;
  entry.row.hidden = false;
  renderIntelDriverAction(key);
  void intelDashboardApi.intelDriverDownloadStatus(entry.kind, release.version).then((status) => {
    if (intelDriverNoticeNodes.get(key) !== entry || entry.release !== release || !entry.row.isConnected) return;
    // A slower startup status response must not overwrite a download that
    // completed after this check began.
    entry.downloaded = entry.downloaded || status.downloaded;
    renderIntelDriverAction(key);
  }).catch(() => undefined);
}
type DashboardPulseLane = {
  key: string;
  gpuLabel: string;
  vramCapacityGiB: number | null;
  history: TelemetrySample[];
  selectedMetric: DashboardPulseId;
  valueNodes: Map<DashboardPulseId, HTMLElement>;
  railValueNodes: Map<DashboardPulseId, HTMLElement>;
  pathNodes: Map<DashboardPulseId, SVGPathElement>;
  areaPathNodes: Map<DashboardPulseId, SVGPathElement>;
  hoverNodes: Map<DashboardPulseId, { surface: HTMLElement; crosshair: HTMLElement; tooltip: HTMLElement; ratio: number | null }>;
  rangeMinNodes: Map<DashboardPulseId, HTMLElement>;
  rangeMaxNodes: Map<DashboardPulseId, HTMLElement>;
  surfaceNodes: Map<DashboardPulseId, HTMLElement>;
  svgNodes: Map<DashboardPulseId, SVGElement>;
  emptyNodes: Map<DashboardPulseId, HTMLElement>;
  gapBandNodes: Map<DashboardPulseId, HTMLElement[]>;
  trailingBandNodes: Map<DashboardPulseId, HTMLElement>;
  trailingDelimiterNodes: Map<DashboardPulseId, HTMLElement>;
  dotNodes: Map<DashboardPulseId, HTMLElement[]>;
  statusNodes: Map<DashboardPulseId, HTMLElement>;
  labelCache: Map<DashboardPulseId, string>;
};
const dashboardPulseLanes = new Map<string, DashboardPulseLane>();
function dashboardDeviceKey(device: { id: number; deviceKey?: string; pciVendorId: string; pciDeviceId: string; bdf: { bus: number; device: number; function: number } }): string {
  return device.deviceKey ?? deviceHardwareKey(device);
}

function dashboardSampleFor(state: AppState, device: { id: number; deviceKey?: string; pciVendorId: string; pciDeviceId: string; bdf: { bus: number; device: number; function: number } }): TelemetrySample | null {
  const key = dashboardDeviceKey(device);
  return state.latestSamples?.[key] ?? (state.deviceId === device.id ? state.latestSample : null);
}

function dashboardVramCapacityBytes(
  device: {
    integrated?: boolean | null;
    mobile?: boolean | null;
    vramBytes?: number | null;
    sharedMemoryBytes?: number | null;
  } | null | undefined,
  sharedMemoryFallbackBytes: number | null = null,
): number | null {
  if (!device) return null;
  if (typeof device.vramBytes === 'number' && Number.isFinite(device.vramBytes) && device.vramBytes > 0) {
    return device.vramBytes;
  }
  const sharedCapacity = typeof device.sharedMemoryBytes === 'number'
    && Number.isFinite(device.sharedMemoryBytes)
    && device.sharedMemoryBytes > 0
    ? device.sharedMemoryBytes
    : null;
  const fallbackCapacity = typeof sharedMemoryFallbackBytes === 'number'
    && Number.isFinite(sharedMemoryFallbackBytes)
    && sharedMemoryFallbackBytes > 0
    ? sharedMemoryFallbackBytes
    : null;
  if (sharedCapacity !== null && (device.integrated === true || device.mobile === true || fallbackCapacity !== null)) {
    return sharedCapacity;
  }
  return fallbackCapacity;
}

function pulseLaneFor(key: string): DashboardPulseLane {
  const existing = dashboardPulseLanes.get(key);
  if (existing) return existing;
  const created: DashboardPulseLane = {
    key,
    gpuLabel: '',
    vramCapacityGiB: null,
    history: [],
    selectedMetric: 'gpu-util',
    valueNodes: new Map(),
    railValueNodes: new Map(),
    pathNodes: new Map(),
    areaPathNodes: new Map(),
    hoverNodes: new Map(),
    rangeMinNodes: new Map(),
    rangeMaxNodes: new Map(),
    surfaceNodes: new Map(),
    svgNodes: new Map(),
    emptyNodes: new Map(),
    gapBandNodes: new Map(),
    trailingBandNodes: new Map(),
    trailingDelimiterNodes: new Map(),
    dotNodes: new Map(),
    statusNodes: new Map(),
    labelCache: new Map(),
  };
  dashboardPulseLanes.set(key, created);
  return created;
}

function rememberDashboardSample(lane: DashboardPulseLane, sample: TelemetrySample | null): void {
  if (!sample) return;
  const last = lane.history[lane.history.length - 1];
  if (last && last.t === sample.t && last.deviceKey === sample.deviceKey) return;
  lane.history = [...lane.history, sample].slice(-DASHBOARD_HISTORY_LIMIT);
}

function pulseSampleValue(id: DashboardPulseId, sample: TelemetrySample): number | undefined {
  if (id === 'gpu-util') return sample.utilPct ?? sample.gpuUtilPct ?? undefined;
  if (id === 'temperature') return sample.tempC;
  if (id === 'power') return sample.powerW;
  return typeof sample.gpuMemUsedBytes === 'number' && Number.isFinite(sample.gpuMemUsedBytes)
    ? sample.gpuMemUsedBytes / (1024 ** 3)
    : undefined;
}

function pulseDisplayValue(id: DashboardPulseId, sample: TelemetrySample | null): string {
  const value = sample ? pulseSampleValue(id, sample) : undefined;
  return id === 'power' ? statValue(value, 1) : id === 'vram' ? (value === undefined ? '-' : value.toFixed(1)) : statValue(value);
}

function pulseRangeValue(id: DashboardPulseId, value: number): string {
  if (id === 'vram') return Number.isInteger(value) ? String(value) : value.toFixed(1);
  return String(Math.round(value));
}

function pulseHoverValue(id: DashboardPulseId, value: number): string {
  return id === 'power' || id === 'vram' ? value.toFixed(1) : String(Math.round(value));
}

function pulseGraphPoints(lane: DashboardPulseLane, id: DashboardPulseId): Array<{ t: number; value: number | null | undefined }> {
  return lane.history
    .map((sample) => ({ t: sample.t, value: pulseSampleValue(id, sample) }))
}

function pulseGraphRange(lane: DashboardPulseLane, id: DashboardPulseId): { min: number; max: number } {
  return {
    min: 0,
    max: id === 'gpu-util' || id === 'temperature'
      ? 100
      : id === 'power'
        ? 400
        : lane.vramCapacityGiB ?? 1,
  };
}

/** One-sentence accessible summary of a lane's missing-data state. */
function sparklineStateSentence(summary: DashboardSparklineSummary): string {
  if (summary.total === 0) return 'no data yet';
  if (summary.finiteCount === 0) return 'no data';
  if (summary.total === 1 && summary.finiteCount === 1) return 'one sample';
  const parts = [`${summary.finiteCount} of ${summary.total} samples`];
  if (summary.hasLeadingMissing) parts.push('missing at start');
  if (summary.hasInternalGap) parts.push('gaps in middle');
  if (summary.hasTrailingMissing) parts.push('missing at end');
  return parts.join(', ');
}

/** Internal missing runs of at least 2 samples, as inclusive index ranges. */
function internalSparklineGapRuns(points: readonly { value: number | null | undefined }[]): Array<{ start: number; end: number }> {
  const runs: Array<{ start: number; end: number }> = [];
  let first = -1;
  let last = -1;
  for (let index = 0; index < points.length; index++) {
    const value = points[index].value;
    if (typeof value === 'number' && Number.isFinite(value)) {
      if (first < 0) first = index;
      last = index;
    }
  }
  if (first < 0) return runs;
  let runStart: number | null = null;
  for (let index = first; index <= last; index++) {
    const value = points[index].value;
    const missing = typeof value !== 'number' || !Number.isFinite(value);
    if (missing && runStart === null) runStart = index;
    if (!missing && runStart !== null) {
      if (index - runStart >= 2) runs.push({ start: runStart, end: index - 1 });
      runStart = null;
    }
  }
  // A 1-sample gap immediately preceding an isolated singleton segment is
  // hatched too (width of one sample slot), so the lone reading reads as
  // separated rather than connected to its predecessor.
  for (const index of sparklineSingletonIndexes(points)) {
    if (index > 0) {
      const before = points[index - 1].value;
      const beforeMissing = typeof before !== 'number' || !Number.isFinite(before);
      const twoBefore = index >= 2 ? points[index - 2].value : undefined;
      // Genuinely internal only: a finite sample must precede the 1-gap.
      // A leading missing sample (no finite before it) is never hatched.
      const runIsSingle = index >= 2 && typeof twoBefore === 'number' && Number.isFinite(twoBefore);
      if (beforeMissing && runIsSingle && !runs.some((run) => run.start <= index - 1 && index - 1 <= run.end)) {
        runs.push({ start: index - 1, end: index - 1 });
      }
    }
  }
  return runs.sort((a, b) => a.start - b.start);
}

/** Indexes of isolated finite samples (segments of length 1) on shown points. */
function sparklineSingletonIndexes(points: readonly { value: number | null | undefined }[]): number[] {
  const indexes: number[] = [];
  const finiteAt = (index: number): boolean => {
    const value = points[index]?.value;
    return typeof value === 'number' && Number.isFinite(value);
  };
  for (let index = 0; index < points.length; index++) {
    if (finiteAt(index) && !finiteAt(index - 1) && !finiteAt(index + 1)) indexes.push(index);
  }
  return indexes;
}

/**
 * Per-lane displayed series: every metric sliced from the shared start
 * (first index where all eligible sensors are finite). View-only; the
 * lane history itself is never mutated.
 */
function laneDisplaySeries(lane: DashboardPulseLane): { viewStart: number; byId: Map<DashboardPulseId, Array<{ t: number; value: number | null | undefined }>> } {
  const series = DASHBOARD_PULSE.map((metric) => pulseGraphPoints(lane, metric.id));
  const viewStart = dashboardSharedStartIndex(series);
  const byId = new Map<DashboardPulseId, Array<{ t: number; value: number | null | undefined }>>();
  DASHBOARD_PULSE.forEach((metric, index) => {
    byId.set(metric.id, series[index].slice(viewStart));
  });
  return { viewStart, byId };
}

function updatePulsePath(lane: DashboardPulseLane, id: DashboardPulseId, label: string, points: Array<{ t: number; value: number | null | undefined }>): void {
  const path = lane.pathNodes.get(id);
  const area = lane.areaPathNodes.get(id);
  if (!path) return;
  const graphRange = pulseGraphRange(lane, id);
  const minNode = lane.rangeMinNodes.get(id);
  const maxNode = lane.rangeMaxNodes.get(id);
  if (minNode) minNode.textContent = pulseRangeValue(id, graphRange.min);
  if (maxNode) maxNode.textContent = pulseRangeValue(id, graphRange.max);
  const paths = dashboardSparklinePaths(points, graphRange.min, graphRange.max);
  path.setAttribute('d', paths.line);
  if (area) area.setAttribute('d', paths.area);
  const { summary } = paths;
  const surface = lane.surfaceNodes.get(id);
  if (surface) surface.dataset.sparklineState = summary.state;
  const emptyNode = lane.emptyNodes.get(id);
  if (emptyNode) {
    const showEmpty = summary.state === 'no-data';
    emptyNode.hidden = !showEmpty;
    if (showEmpty) emptyNode.textContent = summary.total === 0 ? 'Waiting for samples\u2026' : 'No data';
  }
  const bands = lane.gapBandNodes.get(id) ?? [];
  const runs = summary.hasInternalGap ? internalSparklineGapRuns(points) : [];
  bands.forEach((band, bandIndex) => {
    const run = runs[bandIndex];
    if (!run) {
      band.hidden = true;
      return;
    }
    const denom = Math.max(1, points.length - 1);
    band.hidden = false;
    band.style.left = `${(run.start / denom) * 100}%`;
    // At least one displayed slot wide, so a 1-sample internal gap (start
    // === end) still renders a visible hatch instead of a zero-width band.
    band.style.width = `${(Math.max(1, run.end - run.start) / denom) * 100}%`;
  });
  // Trailing missing run: hatch flush to the right edge plus a dashed
  // delimiter at the last finite x. Never for all-missing lanes.
  const trailingBand = lane.trailingBandNodes.get(id);
  const trailingDelimiter = lane.trailingDelimiterNodes.get(id);
  const denom = points.length - 1;
  const hasTrailing = summary.finiteCount > 0 && summary.lastFiniteIndex !== null && denom > 0 && summary.lastFiniteIndex < denom;
  if (trailingBand) {
    trailingBand.hidden = !hasTrailing;
    if (hasTrailing) {
      const lastFinite = summary.lastFiniteIndex!;
      trailingBand.style.left = (lastFinite / denom) * 100 + '%';
      trailingBand.style.width = ((denom - lastFinite) / denom) * 100 + '%';
    }
  }
  if (trailingDelimiter) {
    trailingDelimiter.hidden = !hasTrailing;
    if (hasTrailing) trailingDelimiter.style.left = (summary.lastFiniteIndex! / denom) * 100 + '%';
  }
  // Solid dots on isolated singleton samples (in addition to their dash),
  // clamped fully inside at both edges; the trailing singleton keeps a
  // pool slot when singletons overflow the pool.
  const dots = lane.dotNodes.get(id) ?? [];
  const singletonIndexes = sparklineSingletonIndexes(points);
  const chosenSingletons = singletonIndexes.length <= dots.length
    ? singletonIndexes
    : [...singletonIndexes.slice(0, Math.max(0, dots.length - 1)), singletonIndexes[singletonIndexes.length - 1]];
  dots.forEach((dot, dotIndex) => {
    const sampleIndex = chosenSingletons[dotIndex];
    if (sampleIndex === undefined) {
      dot.hidden = true;
      return;
    }
    const value = points[sampleIndex].value as number;
    const valueSpan = Math.max(0.001, graphRange.max - graphRange.min);
    const yView = Math.max(4, Math.min(34, 34 - ((value - graphRange.min) / valueSpan) * 30));
    const xRatio = points.length <= 1 ? 0.5 : sampleIndex / (points.length - 1);
    dot.hidden = false;
    dot.style.left = xRatio * 100 + '%';
    dot.style.top = (yView / 40) * 100 + '%';
    dot.style.transform = xRatio >= 1 ? 'translate(-100%, -50%)' : xRatio <= 0 ? 'translate(0, -50%)' : 'translate(-50%, -50%)';
  });
  const sentence = sparklineStateSentence(summary);
  const fullLabel = `${lane.gpuLabel} ${label} history: ${sentence}`;
  if (lane.labelCache.get(id) !== fullLabel) {
    lane.labelCache.set(id, fullLabel);
    lane.svgNodes.get(id)?.setAttribute('aria-label', fullLabel);
    const statusNode = lane.statusNodes.get(id);
    if (statusNode) statusNode.textContent = sentence;
  }
}

/**
 * Recompute one metric's hover readout from its retained pointer ratio
 * against the CURRENT lane samples. Called on pointermove and on every lane
 * update, so a stationary pointer tracks finite -> missing -> finite
 * transitions (and all-missing histories) instead of retaining a stale
 * reading. A null ratio (pointer away) hides both elements.
 */
function renderPulseHover(lane: DashboardPulseLane, id: DashboardPulseId, shownPoints?: Array<{ t: number; value: number | null | undefined }>): void {
  const hover = lane.hoverNodes.get(id);
  if (!hover) return;
  const { crosshair, tooltip, ratio } = hover;
  const metric = DASHBOARD_PULSE.find((entry) => entry.id === id);
  const points = shownPoints ?? (metric ? laneDisplaySeries(lane).byId.get(id) ?? [] : []);
  if (!metric || ratio === null || points.length === 0) {
    crosshair.hidden = true;
    tooltip.hidden = true;
    return;
  }
  // Exact-index hover: a gap never borrows a neighbouring sample's value.
  const point = dashboardTelemetryPointAt(points, ratio);
  if (!point) {
    crosshair.style.left = `${ratio * 100}%`;
    crosshair.hidden = false;
    tooltip.textContent = 'No data';
    tooltip.style.left = `${ratio * 100}%`;
    tooltip.style.transform = ratio >= .5 ? 'translateX(-100%)' : 'none';
    tooltip.hidden = false;
    return;
  }
  const exactIndex = points.indexOf(point);
  const snappedRatio = points.length <= 1 ? .5 : exactIndex / (points.length - 1);
  crosshair.style.left = `${snappedRatio * 100}%`;
  crosshair.hidden = false;
  tooltip.textContent = `${pulseHoverValue(id, point.value!)} ${metric.unit}`;
  tooltip.style.left = `${snappedRatio * 100}%`;
  // Keep the readout on the same side as the cursor until it crosses the
  // graph midpoint, then flip it left so the value remains beside the
  // hovered point instead of lagging behind it.
  // At the right edge the tooltip steps clear of the dot/crosshair.
  tooltip.style.transform = snappedRatio >= 1 ? 'translateX(calc(-100% - 8px))' : snappedRatio >= .5 ? 'translateX(-100%)' : 'none';
  tooltip.hidden = false;
}

function updatePulseLane(lane: DashboardPulseLane, sample: TelemetrySample | null): void {
  rememberDashboardSample(lane, sample);
  const display = laneDisplaySeries(lane);
  for (const metric of DASHBOARD_PULSE) {
    const displayValue = pulseDisplayValue(metric.id, sample);
    const latest = sample ? pulseSampleValue(metric.id, sample) : undefined;
    const unknown = typeof latest !== 'number' || !Number.isFinite(latest);
    const valueNode = lane.valueNodes.get(metric.id);
    if (valueNode) {
      valueNode.textContent = displayValue;
      valueNode.classList.toggle('text-unknown', unknown);
    }
    const railValueNode = lane.railValueNodes.get(metric.id);
    if (railValueNode) {
      railValueNode.textContent = displayValue;
      railValueNode.classList.toggle('text-unknown', unknown);
    }
    const shownPoints = display.byId.get(metric.id) ?? [];
    updatePulsePath(lane, metric.id, metric.label, shownPoints);
    renderPulseHover(lane, metric.id, shownPoints);
  }
}

type DashboardRetailArtVariant = 'discrete' | 'integrated';

function dashboardRetailArt(variant: DashboardRetailArtVariant, label: string): SVGSVGElement {
  const svg = svgEl('svg', {
    class: `dashboard-retail-art dashboard-retail-art-${variant}`,
    viewBox: '0 0 180 72',
    role: 'img',
    'aria-label': label,
  });
  if (variant === 'discrete') {
    svg.append(
      svgEl('path', { class: 'dashboard-retail-art-board', d: 'M19 17h119l20 13v25H19c-5 0-9-4-9-9V26c0-5 4-9 9-9Z' }),
      svgEl('path', { class: 'dashboard-retail-art-bracket', d: 'M10 26h10v29H10M159 30h10v25h-10' }),
      svgEl('circle', { class: 'dashboard-retail-art-fan', cx: 65, cy: 38, r: 15 }),
      svgEl('circle', { class: 'dashboard-retail-art-fan', cx: 111, cy: 38, r: 15 }),
      svgEl('circle', { class: 'dashboard-retail-art-fan-core', cx: 65, cy: 38, r: 4 }),
      svgEl('circle', { class: 'dashboard-retail-art-fan-core', cx: 111, cy: 38, r: 4 }),
      svgEl('path', { class: 'dashboard-retail-art-trace', d: 'M27 25h20M27 51h23M128 24h9M128 51h13' }),
      svgEl('path', { class: 'dashboard-retail-art-edge', d: 'M35 58h88l5 6H30Z' }),
    );
  } else {
    svg.append(
      svgEl('rect', { class: 'dashboard-retail-art-package', x: 48, y: 9, width: 84, height: 54, rx: 6 }),
      svgEl('rect', { class: 'dashboard-retail-art-die', x: 67, y: 20, width: 46, height: 32, rx: 3 }),
      svgEl('path', { class: 'dashboard-retail-art-pins', d: 'M40 18h8M40 28h8M40 38h8M40 48h8M132 18h8M132 28h8M132 38h8M132 48h8M61 1v8M73 1v8M85 1v8M97 1v8M109 1v8M61 63v8M73 63v8M85 63v8M97 63v8M109 63v8' }),
      svgEl('path', { class: 'dashboard-retail-art-trace', d: 'M74 28h32M74 36h32M74 44h22' }),
    );
  }
  return svg;
}

function pulseLaneElement(
  lane: DashboardPulseLane,
  gpuLabel: string,
  gpuName: string,
  gpuCaption: string,
  gpuRetailAsset: string | null,
  retailVariant: DashboardRetailArtVariant,
  sample: TelemetrySample | null,
  vramCapacityGiB: number | null,
): HTMLElement {
  lane.vramCapacityGiB = vramCapacityGiB;
  lane.gpuLabel = gpuLabel;
  lane.valueNodes.clear();
  lane.railValueNodes.clear();
  lane.pathNodes.clear();
  lane.areaPathNodes.clear();
  lane.hoverNodes.clear();
  lane.rangeMinNodes.clear();
  lane.rangeMaxNodes.clear();
  lane.surfaceNodes.clear();
  lane.svgNodes.clear();
  lane.emptyNodes.clear();
  lane.gapBandNodes.clear();
  lane.trailingBandNodes.clear();
  lane.trailingDelimiterNodes.clear();
  lane.dotNodes.clear();
  lane.statusNodes.clear();
  lane.labelCache.clear();
  const selectedMetric: DashboardPulseId = DASHBOARD_PULSE.some((metric) => metric.id === lane.selectedMetric)
    ? lane.selectedMetric
    : 'gpu-util';
  lane.selectedMetric = selectedMetric;
  const pulseCards = DASHBOARD_PULSE.map((metric) => {
    const area = svgEl('path', {
      class: 'dashboard-sparkline-area',
      d: 'M 0 34 L 120 34 Z',
      fill: metric.color,
      'fill-opacity': metric.id === 'gpu-util' ? .16 : 0,
    });
    const baseline = svgEl('path', {
      class: 'dashboard-sparkline-baseline',
      d: 'M 0 34 L 120 34',
      fill: 'none',
      'stroke-width': 1,
    });
    const path = svgEl('path', {
      d: 'M 0 20 L 120 20',
      fill: 'none',
      stroke: metric.color,
      'stroke-width': metric.id === 'gpu-util' ? 3.2 : 2,
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
      'vector-effect': 'non-scaling-stroke',
    }) as SVGPathElement;
    const svg = svgEl('svg', {
      class: 'dashboard-sparkline',
      viewBox: '0 0 120 40',
      preserveAspectRatio: 'none',
      role: 'img',
      'aria-label': `${gpuLabel} ${metric.label} history`,
    });
    svg.append(baseline, area, path);
    const grid = el('div', { class: 'dashboard-sparkline-grid', 'aria-hidden': 'true' }, [
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-top' }),
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-mid' }),
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-bottom' }),
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-quarter' }),
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-half' }),
      el('span', { class: 'dashboard-sparkline-grid-line dashboard-sparkline-grid-three-quarter' }),
    ]);
    const crosshair = el('span', { class: 'dashboard-sparkline-crosshair', hidden: true, 'aria-hidden': 'true' });
    const tooltip = el('span', { class: 'dashboard-sparkline-tooltip', hidden: true });
    // Pre-created once per metric render (never per tick): gap-band pool for
    // internal missing runs, the no-data label, and a visually-hidden status
    // span mirrored from the cached accessible sentence.
    const gapBands = Array.from({ length: 6 }, () => el('span', { class: 'dashboard-sparkline-gap', hidden: true, 'aria-hidden': 'true' }));
    const trailingBand = el('span', { class: 'dashboard-sparkline-gap dashboard-sparkline-trailing', hidden: true, 'aria-hidden': 'true' });
    const trailingDelimiter = el('span', { class: 'dashboard-sparkline-trailing-delimiter', hidden: true, 'aria-hidden': 'true' });
    const singletonDots = Array.from({ length: 6 }, () => el('span', { class: 'dashboard-sparkline-dot', hidden: true, 'aria-hidden': 'true' }));
    const emptyLabel = el('span', { class: 'dashboard-sparkline-empty', hidden: true, 'aria-hidden': 'true' });
    const statusNode = el('span', { class: 'dashboard-sparkline-status', 'aria-hidden': 'true' });
    const surface = el('div', { class: 'dashboard-sparkline-surface', 'aria-label': `${gpuLabel} ${metric.label} plot` }, [
      grid,
      ...gapBands,
      trailingBand,
      svg,
      ...singletonDots,
      trailingDelimiter,
      emptyLabel,
      statusNode,
      crosshair,
      tooltip,
    ]);
    surface.addEventListener('pointermove', (event) => {
      const hover = lane.hoverNodes.get(metric.id);
      if (!hover) return;
      const rect = surface.getBoundingClientRect();
      if (rect.width <= 0) return;
      hover.ratio = Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width));
      renderPulseHover(lane, metric.id);
    });
    surface.addEventListener('pointerleave', () => {
      const hover = lane.hoverNodes.get(metric.id);
      if (hover) hover.ratio = null;
      crosshair.hidden = true;
      tooltip.hidden = true;
    });
    const valueNode = el('strong', { class: 'dashboard-pulse-value', text: pulseDisplayValue(metric.id, sample) });
    lane.valueNodes.set(metric.id, valueNode);
    lane.pathNodes.set(metric.id, path);
    lane.areaPathNodes.set(metric.id, area);
    lane.hoverNodes.set(metric.id, { surface, crosshair, tooltip, ratio: null });
    lane.surfaceNodes.set(metric.id, surface);
    lane.svgNodes.set(metric.id, svg);
    lane.emptyNodes.set(metric.id, emptyLabel);
    lane.gapBandNodes.set(metric.id, gapBands);
    lane.trailingBandNodes.set(metric.id, trailingBand);
    lane.trailingDelimiterNodes.set(metric.id, trailingDelimiter);
    lane.dotNodes.set(metric.id, singletonDots);
    lane.statusNodes.set(metric.id, statusNode);
    const rangeMinNode = el('strong', { text: '—' });
    const rangeMaxNode = el('strong', { text: '—' });
    lane.rangeMinNodes.set(metric.id, rangeMinNode);
    lane.rangeMaxNodes.set(metric.id, rangeMaxNode);
    const range = el('div', { class: 'dashboard-sparkline-range', 'aria-label': `${metric.label} graph range` }, [
      el('span', {}, [el('span', { class: 'dashboard-sparkline-range-label', text: 'Min' }), rangeMinNode]),
      el('span', {}, [el('span', { class: 'dashboard-sparkline-range-label', text: 'Max' }), rangeMaxNode]),
    ]);
    const metricEl = el('div', { class: 'dashboard-pulse-metric', dataset: { pulseMetric: metric.id } }, [
      el('div', { class: 'dashboard-pulse-metric-head' }, [
        el('span', { class: 'dashboard-pulse-label', text: metric.label }),
        el('span', { class: 'dashboard-pulse-inline-value' }, [valueNode, el('span', { class: 'dashboard-pulse-unit', text: metric.unit })]),
      ]),
      surface,
      range,
    ]);
    metricEl.hidden = metric.id !== selectedMetric;
    return metricEl;
  });
  // Option I: the rail buttons mirror each metric's live value and switch
  // which single graph is visible. Hidden metrics stay mounted so their
  // sparkline paths and hover state keep updating in place.
  function selectPulseMetric(index: number): void {
    const metric = DASHBOARD_PULSE[index];
    if (!metric) return;
    lane.selectedMetric = metric.id;
    railButtons.forEach((button, buttonIndex) => button.setAttribute('aria-pressed', String(buttonIndex === index)));
    pulseCards.forEach((card, cardIndex) => { card.hidden = cardIndex !== index; });
    window.dispatchEvent(new Event('resize'));
  }
  const railButtons = DASHBOARD_PULSE.map((metric, index) => {
    const latest = sample ? pulseSampleValue(metric.id, sample) : undefined;
    const railValueNode = el('strong', { class: 'dashboard-pulse-rail-value', text: pulseDisplayValue(metric.id, sample) });
    railValueNode.classList.toggle('text-unknown', typeof latest !== 'number' || !Number.isFinite(latest));
    lane.railValueNodes.set(metric.id, railValueNode);
    return el('button', {
      class: 'dashboard-pulse-rail-button',
      type: 'button',
      dataset: { pulseMetric: metric.id },
      'aria-pressed': metric.id === selectedMetric ? 'true' : 'false',
      onClick: () => selectPulseMetric(index),
    }, [
      el('span', { class: 'dashboard-pulse-rail-dot', 'aria-hidden': 'true' }),
      el('span', { class: 'dashboard-pulse-rail-label', text: metric.label }),
      el('span', { class: 'dashboard-pulse-rail-measure' }, [
        railValueNode,
        el('span', { class: 'dashboard-pulse-rail-unit', text: metric.unit }),
      ]),
    ]);
  });
  const metricRail = el('div', {
    class: 'dashboard-pulse-rail',
    role: 'group',
    'aria-label': `${gpuLabel} metrics`,
  }, railButtons);
  const retailArt = dashboardRetailArt(retailVariant, `${gpuLabel} ${retailVariant} GPU artwork`);
  const retailAsset = gpuRetailAsset
    ? el('img', {
        class: 'dashboard-retail-art-asset',
        src: gpuRetailAsset,
        alt: `${gpuLabel} GPU retail artwork`,
        loading: 'eager',
        decoding: 'async',
      }) as HTMLImageElement
    : null;
  if (retailAsset) {
    retailAsset.addEventListener('load', () => { retailArt.setAttribute('hidden', ''); }, { once: true });
    retailAsset.addEventListener('error', () => {
      retailAsset.remove();
      retailArt.removeAttribute('hidden');
    }, { once: true });
  }
  const retailArtSlot = el('div', { class: 'dashboard-retail-art-slot' }, [retailAsset, retailArt]);
  // The normalized device name is the visual column's header: it sits above the
  // artwork so the lane is identifiable even when the art is generic.
  const gpuNameCaption = el('span', { class: 'dashboard-pulse-gpu-name', text: gpuCaption, title: gpuCaption });
  const visualColumn = el('div', { class: 'dashboard-pulse-visual' }, [gpuNameCaption, retailArtSlot]);
  updatePulseLane(lane, sample);
  return el('section', { class: 'dashboard-pulse-lane', dataset: { deviceKey: lane.key } }, [
    el('div', { class: 'dashboard-pulse-hud' }, [
      visualColumn,
      el('div', { class: 'dashboard-pulse-grid' }, [metricRail, ...pulseCards]),
    ]),
  ]);
}

function dashboardPulse(ctx: PageContext): HTMLElement {
  const state = ctx.store.get();
  const gpuOrder = dashboardGpuOrder(state.devices, state.deviceId);
  // The no-device fallback still DRAWS a GPU (the OS controller card), so the
  // badge follows the drawn card there instead of reading "0 GPUs".
  const badgeCount = dashboardGpuBadgeCount(gpuOrder, state.osGpu !== null);
  const devices = gpuOrder.devices;
  const activeDevice = gpuOrder.selected;
  const activeIndex = activeDevice ? devices.findIndex((device) => device.id === activeDevice.id) : -1;
  const entries = activeDevice
    ? [{
        device: activeDevice,
        label: `GPU ${activeIndex >= 0 ? activeIndex + 1 : 1}`,
        name: dashboardGpuDisplayName(activeDevice),
        key: dashboardDeviceKey(activeDevice),
        sample: dashboardSampleFor(state, activeDevice),
        vramCapacityBytes: dashboardVramCapacityBytes(
          activeDevice,
          activeDevice.integrated === true || activeDevice.mobile === true ? state.sysinfo?.ram.totalBytes ?? null : null,
        ),
        caption: gpuDisplayName({
          name: activeDevice.name,
          vendor: activeDevice.gpuVendor,
          // A discrete card's own VRAM only: an iGPU's shared system-memory
          // ceiling is not a GPU capacity and must not be printed as one.
          vramGb: activeDevice.integrated === true || typeof activeDevice.vramBytes !== 'number'
            ? null
            : activeDevice.vramBytes / (1024 ** 3),
        }),
      }]
    : [{
        device: null,
        label: 'System',
        name: state.osGpu?.name ?? 'No GPU selected',
        key: 'system',
        sample: state.latestSample,
        vramCapacityBytes: dashboardVramCapacityBytes(
          state.osGpu,
          state.osGpu?.vramBytes == null ? state.osGpu?.sharedMemoryBytes ?? state.sysinfo?.ram.totalBytes ?? null : null,
        ),
        caption: gpuDisplayName({
          name: state.osGpu?.name ?? null,
          vendor: null,
          vramGb: typeof state.osGpu?.vramBytes === 'number' ? state.osGpu.vramBytes / (1024 ** 3) : null,
        }),
      }];
  const activeKeys = new Set(entries.map((entry) => entry.key));
  for (const key of dashboardPulseLanes.keys()) {
    if (!activeKeys.has(key)) dashboardPulseLanes.delete(key);
  }
  return el('section', { class: 'card dashboard-pulse-card', dataset: { gpuCount: String(badgeCount) } }, [
    el('div', { class: 'dashboard-pulse-heading' }, [
      el('div', { class: 'dashboard-pulse-heading-copy' }, [
        el('h2', { class: 'card-title', text: 'Live Monitoring' }),
      ]),
      el('span', { class: `dashboard-pulse-device${badgeCount ? '' : ' text-unknown' }`, text: `${badgeCount} GPU${badgeCount === 1 ? '' : 's'}` }),
    ]),
    el('div', { class: 'dashboard-pulse-lanes' }, entries.map((entry) => pulseLaneElement(
      pulseLaneFor(entry.key), entry.label, entry.name, entry.caption,
      entry.device ? (() => {
        const aib = aibOf(entry.device.pciSubsysVendorId, entry.device.pciSubsysId);
        return dashboardRetailAssetPath({
          name: entry.device.name,
          gpuVendor: entry.device.gpuVendor,
          pciDeviceId: entry.device.pciDeviceId,
          integrated: entry.device.integrated,
          mobile: entry.device.mobile,
          aibVendor: aib?.vendor,
          aibVendorId: entry.device.pciSubsysVendorId,
          aibModel: aib?.model,
        });
      })() : null,
      entry.device && (entry.device.integrated === true || /\b(?:uhd|iris|vega|integrated|igpu)\b/i.test(entry.device.name)) ? 'integrated' : 'discrete',
      entry.sample,
      entry.vramCapacityBytes === null ? null : entry.vramCapacityBytes / (1024 ** 3),
    ))),
  ]);
}

function updateDashboardPulse(ctx: PageContext): void {
  const state = ctx.store.get();
  const activeDevice = dashboardGpuOrder(state.devices, state.deviceId).selected;
  updatePulseLane(
    pulseLaneFor(activeDevice ? dashboardDeviceKey(activeDevice) : 'system'),
    activeDevice ? dashboardSampleFor(state, activeDevice) : state.latestSample,
  );
}

/** RGB entry point: rendered only on Intel Arc A770 LE cards
 *  (rgbIconVisibleFor gate at both call sites), routed to that card's
 *  RGB page. Deliberately outside the Intel-only driverRow above. */
function rgbLaunchButton(deviceId: number): HTMLElement {
  return el('button', {
    class: 'rgb-launch', type: 'button', title: 'RGB lighting', 'aria-label': 'RGB lighting',
    onClick: () => { window.location.hash = '#/rgb?deviceId=' + encodeURIComponent(String(deviceId)); },
  }, [
    el('span', { class: 'sidebar-icon sidebar-icon-rgb', 'aria-hidden': 'true' }),
  ]);
}

function dashboardGpuCard(device: AppState['devices'][number], index: number, total: number, state: AppState, visible = true): HTMLElement {
  const displayName = dashboardGpuDisplayName(device);
  const sample = dashboardSampleFor(state, device);
  const rebar = rebarState(device.osController);
  const aib = aibOf(device.pciSubsysVendorId, device.pciSubsysId)
    ?? aibOfPnpDeviceId(device.osController?.pnpDeviceId);
  const isAmd = device.gpuVendor === 'amd'
    || /VEN_1002/i.test(String(device.osController?.pnpDeviceId ?? ''))
    || /\b(?:amd|radeon)\b/i.test(device.name);
  const amdUnits = amdComputeUnitsForDashboardDevice(device, state.deviceId, state.vendorInfo);
  const amdCompute = amdUnits !== null ? `${amdUnits} Compute Units` : null;
  const intelKind = intelDriverKind(device.gpuVendor, device.name, device.pciVendorId);
  const installedDriver = decodeDriverVersion(device.osController?.driverVersion ?? device.driverVersion);
  const driverRow = intelKind
    ? el('div', { class: 'kv intel-driver-version-row', 'data-label': 'Installed Driver Version' }, [
        el('span', { class: 'intel-driver-version-value' }, [
          el('span', { class: 'intel-driver-update-content', 'aria-live': 'polite', text: installedDriver ?? '-' }),
          el('button', { class: 'driver-library-launch', type: 'button', title: 'Intel Driver Library', 'aria-label': 'Intel Driver Library', onClick: () => { window.location.hash = `#/driver-library?deviceId=${encodeURIComponent(String(device.id))}`; } }, [
            el('span', { class: 'sidebar-icon sidebar-icon-driver-library', 'aria-hidden': 'true' }),
          ]),
        ]),
      ])
    : null;
  if (driverRow && intelKind && installedDriver) {
    const key = dashboardDeviceKey(device);
    const entry = {
      row: driverRow,
      content: driverRow.querySelector('.intel-driver-update-content') as HTMLElement,
      kind: intelKind,
      installed: installedDriver,
      downloaded: false,
      confirming: false,
      installing: false,
    };
    intelDriverNoticeNodes.set(key, entry);
    intelDriverNoticeStops.push(watchIntelDriverCheck(
      loadIntelDriverCheck, intelKind,
      () => intelDriverNoticeNodes.get(key) === entry && entry.row.isConnected,
      (check) => renderIntelDriverNotice(key, check),
    ));
  }
  return el('section', { class: 'card device-card', hidden: !visible, dataset: { deviceKey: dashboardDeviceKey(device), deviceId: String(device.id) } }, [
    el('div', { class: 'device-card-head' }, [
      el('div', { class: 'hardware-card-heading' }, [
        el('h2', { class: 'card-title', text: gpuSectionLabel(index, total) }),
        hardwareIcon(gpuIconPath(gpuIconKeyOf(device.name, device.gpuVendor, device)), `${displayName} icon`, 'gpu'),
      ]),
      ...(rgbIconVisibleFor(device) ? [el('div', { class: 'device-card-actions' }, [rgbLaunchButton(device.id)])] : []),
    ]),
    el('div', { class: 'card-body kv-grid' }, [
      // ONE direct value span: the supporting-grid rule places every direct
      // span of a .kv row in the same grid cell, so the name and its PCIe
      // suffix must share a single wrapper instead of overlapping.
      el('div', { class: 'kv', 'data-label': 'GPU' }, [
        el('span', { class: 'kv-gpu-identity' }, [
          el('span', { class: 'kv-gpu-name', text: displayName }),
          ...pcieNameSuffix(pcieLinkLookupForIdentity(device, state.sysinfo?.videoControllers), device.integrated === true),
          ...pcieCheckLaunch(device),
        ]),
      ]),
      ...pcieCheckSupplement(device),
      ...(driverRow ? [driverRow] : []),
      el('div', { class: 'kv', 'data-label': 'Board Partner' }, [el('span', {
        class: aib ? undefined : 'text-unknown',
        text: aib ? (aib.model ? `${aib.vendor} (${aib.model})` : aib.vendor) : '-',
      })]),
      el('div', { class: 'kv', 'data-label': 'Compute' }, [el('span', {
        class: (isAmd ? amdCompute !== null : device.numXeCores > 0) ? undefined : 'text-unknown',
        text: isAmd
          ? amdCompute ?? '-'
          : device.numXeCores > 0
            ? `Xe Cores ${device.numXeCores} - Shader Units ${shaderUnits(device.numXeCores)}`
            : '-',
      })]),
      el('div', { class: 'kv', 'data-label': 'Clocks' }, [el('span', {
        class: 'kv-clocks',
        text: dashboardGpuClocksText(sample),
      })]),
      el('div', { class: 'kv', 'data-label': 'VRAM' }, [el('span', { class: 'dashboard-vram-value' }, [
        el('span', { text: vramRowValue(device.vramBytes, device.memType) }),
        el('span', { class: 'dashboard-vram-separator', 'aria-hidden': 'true', text: '·' }),
        el('span', { class: `chip rebar-pill rebar-pill-compact status-${rebar.level}`, text: rebar.label, title: rebar.title }),
      ])]),
      ...(sharedMemoryBytesOf(device, null) !== null
        ? [el('div', { class: 'kv', 'data-label': 'Shared GPU Memory' }, [el('span', { text: `${formatGpuMemoryGb(sharedMemoryBytesOf(device, null))} GB` })])]
        : []),
    ]),
  ]);
}

/** The inline PCIe suffix beside the GPU name, styled exactly like the CPU's
 *  live-frequency span (mono, accent, 650). An unread link is '-' on a
 *  discrete GPU and omitted on a proven integrated one; nothing is fabricated. */
function pcieNameSuffix(lookup: PcieLookup, integrated: boolean): HTMLElement[] {
  const text = formatPcieLink(lookup.link);
  if (text) {
    const description = pcieLinkTooltip(lookup.link) ?? text;
    return [el('span', { class: 'kv-pcie-link', text, title: description, 'aria-label': description })];
  }
  // Neutral reason only: a join failure is never blamed on Windows, and no
  // value is fabricated.
  const unknown = pcieUnknownText(lookup.reason);
  return integrated ? [] : [el('span', { class: 'kv-pcie-link', text: '@ PCIe -', title: unknown, 'aria-label': unknown })];
}

function sharedMemoryBytesOf(
  device: { sharedMemoryBytes?: number | null; osController?: { sharedMemoryBytes?: number | null } | null } | null,
  osGpu: { sharedMemoryBytes?: number | null } | null,
): number | null {
  const bytes = device?.sharedMemoryBytes ?? device?.osController?.sharedMemoryBytes ?? osGpu?.sharedMemoryBytes;
  return typeof bytes === 'number' && Number.isFinite(bytes) && bytes > 0 ? bytes : null;
}

function hardwareIcon(path: string | null, alt: string, kind: 'cpu' | 'gpu'): HTMLElement | null {
  if (!path) return null;
  return el('img', {
    class: `hardware-card-icon hardware-card-icon-${kind}${path.endsWith('/intel-arc-alchemist.webp') ? ' hardware-card-icon-alchemist' : ''}`,
    src: path,
    alt,
    loading: 'eager',
    decoding: 'async',
    dataset: { hardwareIcon: kind },
  });
}

/** M4-H (C3)/M4M (D)/M4N (A): the CPU group of the live readout - Util
 *  FIRST (the planned order), then Core Frequency (M4N: GHz - the shared
 *  ghzFreq helper, the mock's 4300 MHz reads '4.3'), Temperature and the
 *  Power tile (M4N: renamed from Wattage; cpuPowerW from the PowerMeter
 *  counter - the class is often absent on desktops -> honest '-'). */
type LastSessionCardState = {
  catalog: GameCatalogEntry[] | null;
  catalogLoading: Promise<GameCatalogEntry[]> | null;
  timer: number | null;
};

const lastSessionCardState: LastSessionCardState = { catalog: null, catalogLoading: null, timer: null };

function clearLastSessionTimer(): void {
  if (lastSessionCardState.timer !== null) {
    window.clearInterval(lastSessionCardState.timer);
    lastSessionCardState.timer = null;
  }
}

/** The catalog is the single source of truth for the game name and artwork;
 *  cache one read per page visit and reload it only on the manual Refresh. */
async function lastSessionCatalog(force = false): Promise<GameCatalogEntry[]> {
  if (!force && lastSessionCardState.catalog) return lastSessionCardState.catalog;
  if (!force && lastSessionCardState.catalogLoading) return lastSessionCardState.catalogLoading;
  const loading = api.gameCatalogList()
    .then((result) => {
      const catalog = Array.isArray(result?.catalog) ? result.catalog : [];
      lastSessionCardState.catalog = catalog;
      return catalog;
    })
    .catch(() => [] as GameCatalogEntry[]);
  lastSessionCardState.catalogLoading = loading;
  try {
    return await loading;
  } finally {
    if (lastSessionCardState.catalogLoading === loading) lastSessionCardState.catalogLoading = null;
  }
}

function lastSessionStat(label: string, value: string): HTMLElement {
  return el('div', { class: 'kv', 'data-label': label }, [el('span', { text: value })]);
}

function lastSessionEmptyNote(text: string): HTMLElement {
  return el('p', { class: 'card-note dashboard-last-session-empty', text });
}

function renderLastSessionBody(session: GameSession | null, catalog: GameCatalogEntry[]): HTMLElement {
  if (!session) return lastSessionEmptyNote('No completed sessions yet. Play a catalogued game while telemetry is running.');
  const game = resolveSessionGame(session, catalog);
  const artwork = gameArtworkModel(game.banner, game.artwork, game.displayName);
  const summary = formatSessionSummary(session);
  const ended = formatSessionEnded(session.endMs);
  const meta = [ended ? `Ended ${ended}` : '', game.catalogued ? game.exeName : ''].filter(Boolean).join(' · ');
  return el('div', { class: 'dashboard-last-session-content' }, [
    el('div', { class: 'dashboard-last-session-identity' }, [
      el('span', {
        class: `profile-artwork profile-artwork-tone-${artwork.tone}${artwork.hasArtwork ? ' has-artwork' : ''} dashboard-last-session-artwork`,
        dataset: { artwork: artwork.key, hasBanner: artwork.hasBanner ? 'true' : 'false' },
      }, [
        el('img', { src: artwork.src, alt: '', 'aria-hidden': 'true', decoding: 'async' }),
        el('span', { class: 'profile-artwork-initials', text: artwork.initials }),
      ]),
      el('div', { class: 'dashboard-last-session-copy' }, [
        el('div', { class: 'dashboard-last-session-name-row' }, [
          el('strong', { class: 'dashboard-last-session-game', text: game.displayName }),
          ...(game.catalogued ? [] : [el('span', { class: 'chip dashboard-last-session-uncatalogued', text: 'Not in catalog' })]),
        ]),
        el('span', { class: 'dashboard-last-session-meta', text: meta }),
      ]),
    ]),
    el('div', { class: 'card-body kv-grid dashboard-last-session-stats' }, [
      lastSessionStat(summary.durationIsFocusOnly ? 'Duration (focused)' : 'Duration', summary.duration),
      ...(summary.focus !== null ? [lastSessionStat('In focus', summary.focus)] : []),
      lastSessionStat('Frame rate (in focus)', summary.fps === '—' ? 'Not captured' : summary.fps),
      ...(summary.low ? [lastSessionStat('1% low', summary.low)] : []),
      lastSessionStat('GPU temp', summary.temperature),
      lastSessionStat('Power', summary.power),
      lastSessionStat('VRAM', summary.vram),
    ]),
  ]);
}

function renderDashboardLastSessionCard(): HTMLElement {
  const body = el('div', { class: 'dashboard-last-session-body' }, [lastSessionEmptyNote('Loading last session…')]);
  const refresh = el('button', {
    class: 'btn btn-ghost btn-sm dashboard-last-session-refresh',
    type: 'button',
    text: 'Refresh',
  });
  const card = el('section', { class: 'card dashboard-last-session-card', dataset: { lastSession: 'true' } }, [
    el('div', { class: 'dashboard-last-session-head' }, [
      el('h2', { class: 'card-title', text: 'Last session' }),
      refresh,
    ]),
    body,
  ]);
  const load = async (forceCatalog = false): Promise<void> => {
    refresh.disabled = true;
    try {
      const [result, catalog] = await Promise.all([api.gameSessionList(), lastSessionCatalog(forceCatalog)]);
      if (!card.isConnected) return;
      refresh.disabled = false;
      body.replaceChildren(renderLastSessionBody(selectLastSession(Array.isArray(result) ? result : []), catalog));
    } catch {
      if (!card.isConnected) return;
      refresh.disabled = false;
      body.replaceChildren(lastSessionEmptyNote('Session history is unavailable on this host.'));
    }
  };
  refresh.addEventListener('click', () => void load(true));
  void load();
  clearLastSessionTimer();
  lastSessionCardState.timer = window.setInterval(() => {
    if (!card.isConnected) {
      clearLastSessionTimer();
      return;
    }
    void load();
  }, 30_000);
  return card;
}

/** The store slots that decide whether the dashboard must fully re-render. */
function currentSig(ctx: PageContext): DashboardSig {
  const s = ctx.store.get();
  return {
    health: s.health,
    caps: s.caps,
    bootError: s.bootError,
    driverDate: s.driverDate,
    sysinfo: s.sysinfo,
    noIntel: s.noIntel,
    osGpu: s.osGpu,
    // M17d: the vendor-lane static info (the no-Intel VRAM/Compute rows'
    // source) - a status slot (the GPU card re-renders when it lands).
    vendorInfo: s.vendorInfo,
    // M16: the device read-back - the OC status row's stock-state source
    // (an apply from any path refreshes the store state, so the row flips
    // on the re-render).
    state: s.state,
    // Device enumeration can land again after late memory enrichment. Keep
    // it in the static-card signature so the new shared-capacity row appears
    // without waiting for navigation or a telemetry tick.
    devices: s.devices,
  };
}

/** Last full-render signature (module state - telemetry ticks never touch it). */
let lastSig: DashboardSig | null = null;

/** One health row: dot (level-colored) + label + detail line. The M4-A
 *  "OC waiver" row is CLICKABLE while unaccepted (error level): the click
 *  opens the waiver dialog; on Accept the store caps are patched
 *  (waiverAccepted: true) and the dashboard's caps-change full re-render
 *  flips the row green IN PLACE. Accepted -> no click action. */
export const dashboardPage: Page = {
  id: 'dashboard',

  render(container: HTMLElement, ctx: PageContext) {
    lastSig = currentSig(ctx);
    pcieCheckContainer = container;
    pcieCheckContext = ctx;
    const s = ctx.store.get();
    // Dashboard is an inventory view in multi-GPU mode. Focus selection stays
    // on Tuning/Graphics; GPU cards, their numbers, the hero and the Live
    // Monitoring badge all come from ONE enumeration (pure/dashboard.ts).
    const gpuOrder = dashboardGpuOrder(s.devices, s.deviceId);
    const dashboardDevices = gpuOrder.devices;
    pcieCheckState.prune(dashboardDevices);
    const activeDashboardDevice = gpuOrder.selected;
    const activeDashboardKey = activeDashboardDevice ? dashboardDeviceKey(activeDashboardDevice) : null;
    const device = dashboardDevices[0] ?? null;
    const firstSample = device ? dashboardSampleFor(s, device) : s.latestSample;
    const osOnly = device?.synthetic === true && device.backendKind === 'os';
    const noIntelPresentation = (s.noIntel || osOnly) && s.devices.length <= 1;
    // ReBAR is per physical inventory row, never the focused adapter's row.
    const osController: {
      name?: string | null;
      vramBytes?: number | null;
      pnpDeviceId?: string | null;
      driverVersion?: string | null;
      rebarActive?: boolean | null;
      rebarSource?: string | null;
      rebarBarBytes?: number | null;
      rebarDriver?: string | null;
    } | null = device?.osController ?? (!device ? s.sysinfo?.videoControllers?.find((c) => c.name && isRealGpuController(c)) ?? s.osGpu : null);
    const rebarController = osController
      ? { ...osController, rebarActive: osController.rebarActive ?? null }
      : null;
    // M17d: the no-Intel Board-partner decode - the controller's PNPDeviceID
    // SUBSYS through pure/aib.ts (works for ANY GPU); null -> the honest '-'.
    const osAib = aibOfPnpDeviceId(osController?.pnpDeviceId);
    const rebar = rebarState(rebarController);
    const osRebar = rebarState(rebarController);
    const sysRows = cpuCardRows(s.sysinfo);
    const cpuName = s.sysinfo?.cpu?.name ?? '';
    const gpuName = noIntelPresentation ? (s.osGpu?.name ?? '') : (device?.name ?? '');
    const amdGpu = device?.gpuVendor === 'amd'
      || /VEN_1002/i.test(String(osController?.pnpDeviceId ?? s.osGpu?.pnpDeviceId ?? ''))
      || /\b(?:amd|radeon)\b/i.test(gpuName);
    const gpuIcon = gpuIconPath(gpuIconKeyOf(gpuName, device?.gpuVendor, device ?? s.osGpu));
    const deviceSelect = buildDeviceSelect(ctx.store, (id) => void ctx.selectDevice?.(id));

    clear(container);
    clearIntelDriverNotices();
    container.append(
      // UI package 2: Dashboard uses the same hero grammar as the other
      // pages. The existing dashboard-hud-* hooks stay as additive classes
      // so current selectors and ui-verify pins keep working.
      // Dashboard keeps its differences from Graphics/Tuning explicit in
      // gpuFocusSide: bare arc-gpu-focus-label and no fallback value when
      // there is no selector (the empty side column hides itself).
      pageHero({
        kicker: 'SYSTEM OVERVIEW',
        title: 'Dashboard',
        subtitle: 'Hardware inventory and live telemetry for every installed graphics adapter.',
        heroClass: 'arc-page-hero dashboard-hud-header',
        copyClass: 'arc-page-hero-copy dashboard-hud-header-copy',
        titleClass: 'page-title dashboard-hud-title',
        side: gpuFocusSide({
          sideClass: 'arc-page-hero-side dashboard-hud-header-controls arc-gpu-focus',
          deviceSelect,
          labelClass: 'arc-gpu-focus-label',
        }),
      }),

      // Reserved page-level toolbar slot (same grammar as the other pages).
      // It stays empty and collapses until Dashboard gains a page control.
      el('div', { class: 'arc-page-toolbar dashboard-page-toolbar' }),

      dashboardPulse(ctx),

      // Keep the dashboard focused on the hardware inventory and the live
      // telemetry graphs. Capture controls live in Recording.
      el('div', { class: 'card-grid dashboard-supporting-grid' }, [
        // --- M4-D: the CPU & memory card - BEFORE the GPU card. ---
        // M4-D2 (§9): the card title is "CPU & Memory". Fed by the
        // sysinfo:get payload (CIM at boot, mock fixture in --ui-verify);
        // every field degrades honestly to '-' (pure/sysinfo.ts
        // cpuCardRows). The dashboard sig includes sysinfo, so the card
        // re-renders when the boot fetch lands after the first render.
        // M4-D2 (§6): the "Cores / clock" row's clock half is the LIVE
        // frequency (cpuFreqMhz from the telemetry tick, GHz always) - the
        // static cores/threads half comes from the sysinfo payload, the
        // live half updates IN PLACE on ticks like the GPU clocks row.
        el('section', { class: 'card sysinfo-card' }, [
          el('div', { class: 'hardware-card-heading' }, [
            el('h2', { class: 'card-title', text: 'CPU & Memory' }),
            hardwareIcon(cpuIconPath(cpuIconKeyOf(cpuName)), `${cpuName || 'CPU'} icon`, 'cpu'),
          ]),
          el('div', { class: 'card-body kv-grid' }, [
            el('div', { class: 'kv', 'data-label': 'CPU' }, [el('span', { text: sysRows.cpu })]),
            // M4-I (A3): the label is 'Cores / Clock' (the data-label
            // queries in BOTH verify variants follow).
            el('div', { class: 'kv', 'data-label': 'Cores / Clock' }, [
              el('span', { class: 'kv-cores-clock' }, [
                el('span', { text: sysRows.coresClock }),
                el('span', { class: 'kv-live-freq', text: liveFreqRowText(s.latestSample, s.sysinfo?.cpu?.maxClockMhz), title: cpuClockDisplay(s.latestSample?.cpuFreqMhz, s.sysinfo?.cpu?.maxClockMhz, s.latestSample?.cpuFreqSource).title }),
              ]),
            ]),
            // M4-H (C2)/M4J (B)/M4L (A): the Memory row gains the RAM TYPE
            // (DDR5 from Win32_PhysicalMemory.SMBIOSMemoryType via the pure
            // mapping) and the speed half renders in its OWN
            // .kv-static-freq span (sharing the kv-live-freq rule - never
            // that class itself, the onUpdate first-match hazard - N3).
            // M4J: the speed was ALWAYS GHz ("@ 6.0 GHz" - one decimal);
            // M4L: INVERTED back to MHz ("@ 6000 MHz", the '@ ' prefix
            // kept). M4L (F1 grid fix): BOTH spans live inside ONE
            // .kv-memory container span (the .kv-cores-clock precedent) -
            // two sibling spans inside .kv (display:contents) let
            // auto-placement drop the .kv-static-freq span into the NEXT
            // row's label column (the orphan line + the scrambled
            // Mainboard row); .kv-memory { white-space: nowrap } keeps the
            // row on one line.
            el('div', { class: 'kv', 'data-label': 'Memory' }, [
              el('span', { class: 'kv-memory' }, [
                el('span', { text: sysRows.memoryFreq ? `${sysRows.memory} ` : sysRows.memory }),
                ...(sysRows.memoryFreq ? [el('span', { class: 'kv-static-freq', text: sysRows.memoryFreq })] : []),
              ]),
            ]),
            // M4J (B): the 'Mainboard' row replaces the M4-I 'Cache' row -
            // Win32_BaseBoard Manufacturer + Product via the short-map
            // ("ASUSTeK MAXIMUS VII RANGER"); the Product alone when the
            // manufacturer is unknown; '-' when neither.
            el('div', { class: 'kv', 'data-label': 'Mainboard' }, [el('span', { text: sysRows.mainboard })]),
          ]),
        ]),

        // --- GPU cards ---
        // M152: with multiple adapters each card is a complete physical-GPU
        // readout. The focused-device selector is intentionally absent here;
        // Tuning/Graphics retain their own target selectors.
        ...(noIntelPresentation
          ? [
              el('section', { class: 'card device-card', dataset: device ? { deviceKey: dashboardDeviceKey(device) } : undefined }, [
                el('div', { class: 'device-card-head' }, [
                  el('div', { class: 'hardware-card-heading' }, [
                    el('h2', { class: 'card-title', text: gpuSectionLabel(0, gpuOrder.count) }),
                    hardwareIcon(gpuIcon, `${gpuName || 'GPU'} icon`, 'gpu'),
                  ]),
                  ...(device && rgbIconVisibleFor(device) ? [el('div', { class: 'device-card-actions' }, [rgbLaunchButton(device.id)])] : []),
                ]),
                // M4-I (D3)/M17d: the no-Intel branch renders the real OS
                // and vendor rows, with every unavailable field honest.
                el('div', { class: 'card-body kv-grid' }, [
                  el('div', { class: 'kv', 'data-label': 'GPU' }, [
                    el('span', { class: 'kv-gpu-identity' }, [
                      el('span', { class: 'kv-gpu-name', text: s.osGpu?.name ?? '-' }),
                      ...pcieNameSuffix(pcieLinkLookupForIdentity(s.osGpu, s.sysinfo?.videoControllers), device?.integrated === true),
                      ...pcieCheckLaunch(device),
                    ]),
                  ]),
                  ...pcieCheckSupplement(device),
                  el('div', { class: 'kv', 'data-label': 'Board Partner' }, [
                    el('span', {
                      class: osAib ? undefined : 'text-unknown',
                      text: osAib ? (osAib.model ? `${osAib.vendor} (${osAib.model})` : osAib.vendor) : '-',
                    }),
                  ]),
                  el('div', { class: 'kv', 'data-label': 'Installed Driver Version' }, [el('span', { text: decodeDriverVersion(osController?.driverVersion ?? '') ?? '-' })]),
                  el('div', { class: 'kv', 'data-label': 'Compute' }, [el('span', {
                    class: (amdGpu
                      ? typeof s.vendorInfo?.computeUnits === 'number' && s.vendorInfo.computeUnits > 0
                      : typeof s.vendorInfo?.computeCores === 'number' && s.vendorInfo.computeCores > 0) ? undefined : 'text-unknown',
                    text: amdGpu
                      ? typeof s.vendorInfo?.computeUnits === 'number' && Number.isFinite(s.vendorInfo.computeUnits) && s.vendorInfo.computeUnits > 0
                        ? `${s.vendorInfo.computeUnits} Compute Units`
                        : '-'
                      : typeof s.vendorInfo?.computeCores === 'number' && Number.isFinite(s.vendorInfo.computeCores) && s.vendorInfo.computeCores > 0
                        ? `${s.vendorInfo.computeCores} Cores`
                        : '-',
                  })]),
                  el('div', { class: 'kv', 'data-label': 'Clocks' }, [el('span', { class: 'kv-clocks', text: dashboardGpuClocksText(firstSample) })]),
                  el('div', { class: 'kv', 'data-label': 'VRAM' }, [el('span', { class: 'dashboard-vram-value' }, [
                    el('span', { text: vramRowValue(s.vendorInfo?.vramBytes ?? s.osGpu?.vramBytes, null) }),
                    el('span', { class: 'dashboard-vram-separator', 'aria-hidden': 'true', text: '·' }),
                    el('span', { class: `chip rebar-pill rebar-pill-compact status-${osRebar.level}`, text: osRebar.label, title: osRebar.title }),
                  ])]),
                  ...(sharedMemoryBytesOf(null, s.osGpu) !== null
                    ? [el('div', { class: 'kv', 'data-label': 'Shared GPU Memory' }, [el('span', { text: `${formatGpuMemoryGb(sharedMemoryBytesOf(null, s.osGpu))} GB` })])]
                    : []),
                ]),
                el('p', { class: 'card-note', text: 'Non supported GPU - overclocking requires an Intel Arc GPU; this state is permanent on non-Intel machines.' }),
              ]),
            ]
          : device
            ? [dashboardGpuCard(device, 0, gpuOrder.count, s, activeDashboardKey === null || dashboardDeviceKey(device) === activeDashboardKey)]
            : [el('section', { class: 'card device-card' }, [el('div', { class: 'card-body', text: s.bootError ?? 'Searching for a graphics device…' })])]),

        ...dashboardDevices.slice(1).map((gpu, index) => dashboardGpuCard(gpu, index + 1, gpuOrder.count, s, activeDashboardKey === null || dashboardDeviceKey(gpu) === activeDashboardKey)),

        // Bottom of the Dashboard: the most recent completed game session.
        // It participates in the same supporting grid (and therefore the same
        // card grammar); CSS spans it across every column.
        renderDashboardLastSessionCard(),
      ]),
    );
    refreshPcieCheckDom();
  },

  leave() {
    clearIntelDriverNotices();
    clearLastSessionTimer();
    pcieCheckState.clear();
    pcieCheckContainer = null;
    pcieCheckContext = null;
  },

  onUpdate(container: HTMLElement, ctx: PageContext) {
    // Full re-render only when a status slot changed (boot probe, boot
    // errors) - NOT on telemetry ticks. A tick refreshes the live cards and
    // capture buttons in place.
    const sig = currentSig(ctx);
    if (dashboardNeedsFullRender(lastSig, sig)) {
      lastSig = sig;
      dashboardPage.render(container, ctx);
      return;
    }
    // M2C-B B8 (M4-D update): the device-card COMBINED clocks row
    // tracks the latest sample in place (the card itself only re-renders
    // on status changes). M17d: the no-Intel branch is wired the same way -
    // the vendor lane's sample (NVML clock graphics = gpuClockMhz +
    // NVML_CLOCK_MEM = memClockMhz) through the same one-format pure
    // helper on ticks (the pre-M17d noIntel flag skipped the row).
    const live = ctx.store.get();
    const clockNodes = container.querySelectorAll<HTMLElement>('.device-card[data-device-key] .kv[data-label="Clocks"] span');
    clockNodes.forEach((clocksValue) => {
      const key = clocksValue.closest<HTMLElement>('.device-card')?.dataset.deviceKey;
      const liveDevice = live.devices.find((candidate) => dashboardDeviceKey(candidate) === key) ?? null;
      const sample = liveDevice ? dashboardSampleFor(live, liveDevice) : null;
      clocksValue.textContent = dashboardGpuClocksText(sample);
    });
    // A no-device system card has no physical key. Keep its existing
    // OS/vendor clock path alive for that explicit fallback view.
    if (live.devices.length === 0) {
      const clocksValue = container.querySelector<HTMLElement>('.card-grid .kv[data-label="Clocks"] span');
      if (clocksValue) clocksValue.textContent = dashboardGpuClocksText(live.latestSample);
    }
    // M4-D2 (§6): the CPU card's "Cores / clock" LIVE half (the current
    // frequency, GHz always) tracks the telemetry tick in place - same
    // pattern as the GPU clocks row.
    const liveFreq = container.querySelector<HTMLElement>('.sysinfo-card .kv-live-freq');
    if (liveFreq) {
      const state = ctx.store.get();
      liveFreq.textContent = liveFreqRowText(state.latestSample, state.sysinfo?.cpu?.maxClockMhz);
      liveFreq.title = cpuClockDisplay(state.latestSample?.cpuFreqMhz, state.sysinfo?.cpu?.maxClockMhz, state.latestSample?.cpuFreqSource).title;
    }
    updateDashboardPulse(ctx);
  },

};
