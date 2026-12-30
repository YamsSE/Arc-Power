// Arc Power - Monitoring page (M2b-B/M168): a compact Metrics surface fed by
// the telemetry IPC push. CPU, system memory, and every physical GPU get
// their own independently collapsible readout panel; GPU history remains in
// one rolling Canvas trend per signal and per adapter with the same 60-sample
// pulse window as Dashboard (about 35 seconds at the stock 600 ms cadence).
// Trend cards start collapsed so the page stays dense on entry.
// There is no FPS card: a renderer-wide 1 s poll of the fps-poll IPC channel
// (native FPS provider: RTSS shared memory first, then the PresentMon sidecar)
// updates the shared latest FPS sample the monitor-log FPS columns and the
// overlay-settings preview read. The poll runs for the lifetime of the renderer
// rather than only while Monitoring is mounted, so logging and the overlay
// preview stay fresh on every page. When no present data is being captured
// the sample is null and those consumers degrade honestly - never an error.
//
// M168: the former two-group readout is replaced by the Metrics panel grid;
// each panel owns its own dropdown and all fields stay bound to the matching
// physical adapter. The right rail is the single Log to file control surface.
//
// The graph math lives in pure/graph.ts (series push, time-window trim,
// min/max scaling, downsampling - unit-tested); this file only owns the DOM
// and the thin Canvas drawing.

import { el, clear } from '../dom.ts';
import { temperatureSeverity, type ThermalSeverity } from '../pure/thermal.ts';
import { DEFAULT_THEME } from '../pure/theme.ts';
import type { AppState, Page, PageContext } from '../router.ts';
import { consumeOverlayViewRequest } from '../router.ts';
import { api } from '../ipc.ts';
import type { DeviceInfo, FpsSample, StabilityLoadProfile, StabilityRunStatus, StabilityThreshold, TelemetrySample } from '../types.ts';
import { effectiveMonitorLogPath, getMonitorLogMetrics, getMonitorLogToFile, setLatestFpsSample, setMonitorLogDir, setMonitorLogMetrics, setMonitorLogToFile } from '../log-state.ts';
import { toast } from '../components/toast.ts';
import { cpuClockDisplay } from '../pure/sysinfo.ts';
import { formatGpuMemoryGb, gpuMemoryLabel } from '../pure/gpu-memory.ts';
import { chipLabelGpu } from '../pure/chip-label.ts';
import { deviceHardwareKey, stripVramSuffix } from '../pure/device.ts';
import { dashboardGpuOrder, gpuSectionLabel } from '../pure/dashboard.ts';
import { clearOverlayHeroStatus, renderOverlaySettings } from './overlay-settings.ts';
import { buildDropdown, type DropdownElement } from '../components/dropdown.ts';
import { createSegmentedControl, type SegmentedControl } from '../components/segmented-control.ts';
import { pageHero } from '../components/page-hero.ts';
import { collapsibleSectionBody, collapsibleSectionToggleButton, setCollapsibleSectionCollapsed } from '../components/collapsible-section.ts';
import { readCardCollapsed, writeCardCollapsed } from '../pure/card-collapse.ts';
import {
  upsertSeriesPoint,
  trimSeriesWindow,
  nearestSampleIndex,
} from '../pure/graph.ts';
import type { SeriesPoint } from '../pure/graph.ts';
import {
  clampGraphTooltipPosition,
  formatMonitoringGraphValue,
  graphDrawnPoints,
  graphSamplePosition,
  MONITORING_GRAPH_PLOT_BOTTOM_PX,
  monitoringGraphPlotHeight,
  monitoringGraphRangeForMax,
  monitoringGraphSegment,
} from '../pure/monitoring-graph.ts';
import {
  createGraphPaletteCache,
  TELEMETRY_HISTORY_POINTS,
  TELEMETRY_HISTORY_WINDOW_LABEL,
  TELEMETRY_HISTORY_WINDOW_S,
  TELEMETRY_POLL_MS_DEFAULT,
  telemetrySeriesRole,
  type GraphPalette,
} from '../pure/telemetry-visuals.ts';
import {
  STABILITY_ABORT_REASON_COPY, STABILITY_CADENCE_DEFAULT_MS, stabilityAbortReasonCopy,
  stabilityDialogOutcome, stabilityLabBadgeView, stabilityLabStatusView, stabilityRevertView,
  stabilitySegmentOutcome, stabilityStressRevertView,
} from '../pure/stability-outcome.ts';
import { STABILITY_TEST_NAME, stabilityLoadLabel, stabilityTestSummary } from '../pure/stability-copy.ts';
import { TDR_RESTART_NOTE } from '../pure/tdr-policy.ts';
import { formatTelemetryValue } from '../pure/telemetry-value.ts';

const FPS_POLL_MS = 1000;
// Retained invisible poll (no FPS card on this page): pollFps feeds only the
// shared latest FPS sample (log-state) for the monitor-log FPS columns and
// the overlay-settings preview. Native provider order: RTSS first, then the
// PresentMon sidecar; both silent -> a null sample, never an error.

interface MonState {
  deviceId: number | null;
  series: Record<string, SeriesPoint[]>;
  dirtySeries: Set<string>;
  fullRedrawPending: boolean;
  metricCanvases: Map<string, HTMLCanvasElement>;
  graphCeilings: Map<string, number>;
  rangeNodes: Map<string, { line: HTMLElement; unit: HTMLElement }>;
  metricGraphs: Map<string, MetricGraphOverlay>;
  metricBindings: MetricBinding[];
}

interface MetricReadout {
  value: string;
  unit: string;
  severity?: ThermalSeverity | null;
  title?: string;
}

interface MetricBinding {
  category: string;
  label: string;
  logMetricId: string;
  node: HTMLElement;
  valueNode: HTMLElement;
  unitNode: HTMLElement;
  read: (state: AppState) => MetricReadout;
}

let mon: MonState | null = null;
let fpsPollStarted = false;
let graphRedrawFrame: number | null = null;
let monitoringResizeObserver: ResizeObserver | null = null;
const miniCanvasLayouts = new WeakMap<HTMLCanvasElement, { width: number; height: number; dpr: number }>();
// The stress dialog is recreated when the Monitoring tab is rendered. Keep
// the dismissed result identity outside that DOM so a tab switch cannot
// resurrect the same completed run.
let dismissedStabilityRunId: string | null = null;

// M9: the Monitoring page's sub-view - 'monitoring' = the readout grid +
// canvas graphs, 'overlay' = the overlay settings content. Module-level
// (persists across re-renders - a navigation re-entry must not drop the
// active view, the Tuning pattern); the #/overlay alias + the Settings
// "Overlay settings" button force 'overlay' via consumeOverlayViewRequest
// at render.
let monView: 'monitoring' | 'overlay' = 'monitoring';
let viewContainer: HTMLElement | null = null;

/**
 * Drop all DOM-owned Monitoring graph bindings while preserving the rolling
 * sample history. The Overlay sub-view replaces the graph DOM in-place, so a
 * binding that survives that transition would keep detached canvases alive
 * and let telemetry redraw work target nodes the user can no longer see.
 */
function clearMonitoringGraphBindings(): void {
  if (graphRedrawFrame !== null) {
    window.cancelAnimationFrame(graphRedrawFrame);
    graphRedrawFrame = null;
  }
  monitoringResizeObserver?.disconnect();
  monitoringResizeObserver = null;
  if (!mon) return;
  mon.metricCanvases.clear();
  mon.rangeNodes.clear();
  mon.metricGraphs.clear();
  mon.metricBindings = [];
}

const graphPaletteCache = createGraphPaletteCache();

/**
 * Resolved graph palette for the current theme. getComputedStyle forces style
 * resolution, so the cache re-reads the tokens only when the data-theme key
 * changes (applyTheme sets the attribute, then redrawMonitoringGraphs forces a
 * repaint) - never once per animation frame.
 */
function graphPalette(): GraphPalette {
  const themeKey = document.documentElement.dataset.theme ?? DEFAULT_THEME;
  return graphPaletteCache.get(themeKey, (name) => getComputedStyle(document.documentElement).getPropertyValue(name));
}

function memoryGb(bytes: number | null | undefined): string {
  return typeof bytes === 'number' && Number.isFinite(bytes) && bytes > 0 ? (bytes / 1e9).toFixed(1) : '-';
}

function deviceKeyOf(device: DeviceInfo): string {
  return device.deviceKey ?? deviceHardwareKey(device);
}

function sampleForDevice(state: AppState, device: DeviceInfo): TelemetrySample | null {
  return state.latestSamples[deviceKeyOf(device)] ?? (state.deviceId === device.id ? state.latestSample : null);
}

function systemSample(state: AppState): TelemetrySample | null {
  return state.latestSample ?? Object.values(state.latestSamples)[0] ?? null;
}

function defaultFpsDevice(state: AppState): DeviceInfo | null {
  return state.devices.find((device) => device.displayActive === true)
    ?? state.devices.find((device) => device.id === state.deviceId)
    ?? state.devices[0]
    ?? null;
}

function shortGpuName(device: DeviceInfo): string {
  const plainName = stripVramSuffix(device.name);
  return chipLabelGpu(plainName) ?? plainName;
}

function shortGpuNameFromName(name: string | null | undefined): string {
  const plainName = stripVramSuffix(String(name ?? 'GPU'));
  return chipLabelGpu(plainName) ?? plainName;
}

function gpuGraphKey(deviceKey: string, segmentId: string): string {
  return `gpu:${encodeURIComponent(deviceKey)}:${segmentId}`;
}

interface MetricGraphOverlay {
  surface: HTMLElement;
  canvas: HTMLCanvasElement;
  tooltip: HTMLElement;
  crosshair: HTMLElement;
  yMax: HTMLElement;
  yMin: HTMLElement;
  pointerRatio: number | null;
}

function systemGraphKey(segmentId: string): string {
  return `system-${segmentId}`;
}

function setGraphCeiling(seriesId: string, value: number | null | undefined): void {
  if (!mon || !Number.isFinite(value) || Number(value) <= 0) return;
  const previous = mon.graphCeilings.get(seriesId) ?? 0;
  if (Number(value) > previous) {
    mon.graphCeilings.set(seriesId, Number(value));
    mon.dirtySeries.add(seriesId);
  }
}

/**
 * Seed capacity ceilings from the current machine. The same map receives
 * per-series high-water marks from pushMetricSeries, so a transient value
 * above a default or physical capacity remains visible for this session.
 */
function refreshMonitoringGraphCeilings(state: AppState): void {
  if (!mon) return;
  const ramBytes = state.sysinfo?.ram.totalBytes;
  if (Number.isFinite(ramBytes) && Number(ramBytes) > 0) {
    const ramGb = Number(ramBytes) / 1e9;
    setGraphCeiling(systemGraphKey('ram-used'), ramGb);
    setGraphCeiling(systemGraphKey('ram-capacity'), ramGb);
  }
  const seedGpuVramCeiling = (key: string, vramBytes: number | null | undefined, sharedMemoryBytes?: number | null, useShared = false): void => {
    // Dedicated capacity is preferred. Integrated/mobile adapters expose
    // shared capacity instead, which is meaningful for their shared-memory
    // graph.
    const capacityBytes = vramBytes ?? (useShared ? sharedMemoryBytes : null);
    if (Number.isFinite(capacityBytes) && Number(capacityBytes) > 0) {
      setGraphCeiling(gpuGraphKey(key, 'vram'), Number(capacityBytes) / 1e9);
    }
  };
  state.devices.forEach((device) => {
    seedGpuVramCeiling(
      device.deviceKey ?? deviceHardwareKey(device),
      device.vramBytes,
      device.sharedMemoryBytes,
      device.integrated === true || device.mobile === true,
    );
  });
  if (state.devices.length === 0 && state.osGpu) {
    seedGpuVramCeiling('vendor', state.osGpu.vramBytes, state.osGpu.sharedMemoryBytes, true);
  }
}

function graphSegment(seriesId: string): string {
  return monitoringGraphSegment(seriesId);
}

function pushMetricSeries(seriesId: string, t: number, value: number | undefined): void {
  if (!mon || value === undefined || !Number.isFinite(value)) return;
  setGraphCeiling(seriesId, value);
  const current = mon.series[seriesId] ?? [];
  // onUpdate can run once for each adapter while the other adapter's latest
  // sample is unchanged. The pure upsert helper skips identical duplicates,
  // replaces a changed tail in place, and only sorts the rare old timestamp.
  const next = upsertSeriesPoint(current, t, value, TELEMETRY_HISTORY_POINTS);
  if (next === current) return;
  mon.series[seriesId] = trimSeriesWindow(
    next,
    t,
    TELEMETRY_HISTORY_WINDOW_S,
  );
  mon.dirtySeries.add(seriesId);
}

function updateMetricBindings(state: AppState): void {
  if (!mon) return;
  for (const binding of mon.metricBindings) {
    const readout = binding.read(state);
    binding.valueNode.textContent = readout.value;
    binding.unitNode.textContent = readout.unit;
    binding.node.title = readout.title ?? '';
    if (readout.severity) binding.valueNode.dataset.severity = readout.severity;
    else delete binding.valueNode.dataset.severity;
  }
}

function metricNode(
  label: string,
  read: (state: AppState) => MetricReadout,
  state: AppState,
  extraClass = '',
  category = 'system',
  seriesId?: string,
  logMetricId = `${category}:${label}`,
): HTMLElement {
  const readout = read(state);
  const valueNode = el('div', { class: 'telemetry-metric-value stat-value', text: readout.value });
  const unitNode = el('div', { class: 'telemetry-metric-unit stat-unit', text: readout.unit });
  const sparkline = seriesId
    ? el('canvas', { class: 'telemetry-metric-sparkline' })
    : el('div', { class: 'telemetry-metric-sparkline telemetry-metric-sparkline-empty', 'aria-hidden': 'true' });
  const graph = el('div', { class: 'telemetry-metric-graph' }, [
    seriesId && sparkline instanceof HTMLCanvasElement
      ? graphSurface(seriesId, label, sparkline)
      : sparkline,
  ]);
  if (seriesId && mon) {
    // One compact "12 - 98 %" line instead of two labelled readouts; the unit
    // stays live because it reads the same unit node the value line updates.
    const rangeLine = el('span', { class: 'telemetry-graph-range-line', text: '-' });
    mon.rangeNodes.set(seriesId, { line: rangeLine, unit: unitNode });
    graph.append(el('div', { class: 'telemetry-graph-range', 'aria-label': `${label} graph range` }, [rangeLine]));
  }
  const node = el('div', { class: `telemetry-metric stat-tile${extraClass ? ` ${extraClass}` : ''}`, dataset: { metricId: `${category}:${label}` } }, [
    el('div', { class: 'telemetry-metric-copy' }, [
      el('div', { class: 'telemetry-metric-value-line' }, [valueNode, unitNode]),
      el('div', { class: 'telemetry-metric-label stat-label', text: label }),
    ]),
    graph,
  ]);
  node.title = readout.title ?? '';
  if (mon) {
    mon.metricBindings.push({ category, label, logMetricId, node, valueNode, unitNode, read });
    if (seriesId && sparkline instanceof HTMLCanvasElement) mon.metricCanvases.set(seriesId, sparkline);
  }
  return node;
}

function cpuMetricNodes(state: AppState): HTMLElement[] {
  return [
    metricNode('Util', (s) => ({ value: formatTelemetryValue(systemSample(s)?.cpuUtilPct), unit: '%' }), state, '', 'cpu', systemGraphKey('cpu-util'), 'cpu-util'),
    metricNode('Core Frequency', (s) => cpuClockDisplay(systemSample(s)?.cpuFreqMhz, s.sysinfo?.cpu?.maxClockMhz, systemSample(s)?.cpuFreqSource), state, '', 'cpu', systemGraphKey('cpu-clock'), 'cpu-clock'),
    metricNode('Temperature', (s) => { const value = systemSample(s)?.cpuTempC; return { value: formatTelemetryValue(value), unit: '°C', severity: temperatureSeverity(value, 'cpu') }; }, state, '', 'cpu', systemGraphKey('cpu-temp'), 'cpu-temp'),
    metricNode('Power', (s) => ({ value: formatTelemetryValue(systemSample(s)?.cpuPowerW, 1), unit: 'W' }), state, '', 'cpu', systemGraphKey('cpu-power'), 'cpu-power'),
  ];
}

function systemMetricNodes(state: AppState): HTMLElement[] {
  return [
    metricNode('RAM in use', (s) => ({ value: memoryGb(systemSample(s)?.memoryUsedBytes), unit: 'GB' }), state, '', 'system-memory', systemGraphKey('ram-used'), 'system-memory'),
    metricNode('RAM capacity', (s) => ({ value: memoryGb(s.sysinfo?.ram.totalBytes), unit: 'GB' }), state, '', 'system-memory', systemGraphKey('ram-capacity'), 'system-memory-capacity'),
  ];
}

function gpuMetricNodes(device: DeviceInfo | null, state: AppState): HTMLElement[] {
  const readSample = (s: AppState): TelemetrySample | null => device ? sampleForDevice(s, device) : systemSample(s);
  const sample = readSample(state);
  const sharedMemoryGpu = device?.integrated === true || device?.mobile === true;
  // Built-in/mobile adapters do not expose a physical board fan through the
  // Intel telemetry surface. Do not render an empty Fan 1 tile for them.
  const fanCount = sharedMemoryGpu ? 0 : Math.max(1, sample?.fanRpm?.length ?? 1);
  const category = device ? `gpu-${device.id}` : 'gpu-vendor';
  const series = (segmentId: string): string | undefined => gpuGraphKey(device ? deviceKeyOf(device) : 'vendor', segmentId);
  const nodes = [
    metricNode('Util', (s) => {
      const v = readSample(s);
      return { value: formatTelemetryValue(v?.utilPct ?? v?.gpuUtilPct), unit: '%' };
    }, state, '', category, series('util'), 'gpu-util'),
    metricNode('Core clock', (s) => ({ value: formatTelemetryValue(readSample(s)?.gpuClockMhz), unit: 'MHz' }), state, '', category, series('clock'), 'gpu-clock'),
    metricNode('Voltage', (s) => ({ value: formatTelemetryValue(readSample(s)?.gpuVoltageV, 3), unit: 'V' }), state, '', category, series('voltage'), 'gpu-voltage'),
    metricNode('Temperature', (s) => { const value = readSample(s)?.tempC; return { value: formatTelemetryValue(value), unit: '°C', severity: temperatureSeverity(value, 'gpu') }; }, state, '', category, series('temp'), 'gpu-temperature'),
    metricNode('Power', (s) => ({ value: formatTelemetryValue(readSample(s)?.powerW, 1), unit: 'W' }), state, '', category, series('power'), 'gpu-power'),
  ];
  for (let fan = 0; fan < fanCount; fan++) {
    nodes.push(metricNode(`Fan ${fan + 1}`, (s) => ({ value: formatTelemetryValue(readSample(s)?.fanRpm?.[fan]), unit: 'RPM' }), state, '', category, fan === 0 ? series('fan') : undefined, fan === 0 ? 'gpu-fan' : `gpu-fan-${fan + 1}`));
  }
  return nodes;
}

function gpuMemoryMetricNodes(device: DeviceInfo | null, state: AppState): HTMLElement[] {
  const readSample = (s: AppState): TelemetrySample | null => device ? sampleForDevice(s, device) : systemSample(s);
  const category = device ? `gpu-memory-${device.id}` : 'gpu-memory-vendor';
  const sharedMemoryGpu = device?.integrated === true || device?.mobile === true;
  if (sharedMemoryGpu) {
    return [
      metricNode('Shared memory in use', (s) => {
        const v = readSample(s);
        return { value: formatGpuMemoryGb(v?.gpuMemUsedBytes), unit: 'GB shared' };
      }, state, '', category, gpuGraphKey(device ? deviceKeyOf(device) : 'vendor', 'vram'), 'gpu-shared-memory'),
    ];
  }
  return [
    metricNode('VRAM in use', (s) => {
      const v = readSample(s);
      return { value: formatGpuMemoryGb(v?.gpuMemUsedBytes), unit: gpuMemoryLabel(v?.gpuMemorySource) === 'VRAM' ? 'GB' : 'GB shared' };
    }, state, '', category, gpuGraphKey(device ? deviceKeyOf(device) : 'vendor', 'vram'), 'gpu-vram'),
    metricNode('Memory clock', (s) => ({ value: formatTelemetryValue(readSample(s)?.memClockMhz), unit: 'MHz' }), state, '', category, gpuGraphKey(device ? deviceKeyOf(device) : 'vendor', 'mem-clock'), 'gpu-memory-clock'),
    metricNode('VRAM temp', (s) => { const value = readSample(s)?.vramTempC; return { value: formatTelemetryValue(value), unit: '°C', severity: temperatureSeverity(value, 'vram') }; }, state, '', category, gpuGraphKey(device ? deviceKeyOf(device) : 'vendor', 'vram-temp'), 'gpu-vram-temperature'),
  ];
}

function monitoringSeriesColor(seriesId: string, palette: GraphPalette): string {
  return palette.series[telemetrySeriesRole(graphSegment(seriesId))];
}

function graphRangeValue(seriesId: string, value: number): string {
  return formatMonitoringGraphValue(seriesId, value);
}

function seriesObservedRange(points: SeriesPoint[]): { min: number; max: number } | null {
  if (points.length === 0) return null;
  let min = Infinity;
  let max = -Infinity;
  for (const point of points) {
    if (point.v < min) min = point.v;
    if (point.v > max) max = point.v;
  }
  return Number.isFinite(min) && Number.isFinite(max) ? { min, max } : null;
}

function graphSurface(
  seriesId: string,
  label: string,
  canvas: HTMLCanvasElement,
): HTMLElement {
  const yMax = el('span', { class: 'telemetry-graph-axis-label telemetry-graph-axis-y telemetry-graph-axis-y-max', hidden: true });
  const yMin = el('span', { class: 'telemetry-graph-axis-label telemetry-graph-axis-y telemetry-graph-axis-y-min', hidden: true });
  const crosshair = el('span', { class: 'telemetry-graph-crosshair', hidden: true, 'aria-hidden': 'true' });
  const tooltip = el('span', { class: 'telemetry-graph-tooltip', hidden: true, role: 'status' });
  const grid = el('div', { class: 'telemetry-graph-grid', 'aria-hidden': 'true' }, [
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-h telemetry-graph-grid-top' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-h telemetry-graph-grid-mid' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-h telemetry-graph-grid-bottom' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-v telemetry-graph-grid-left' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-v telemetry-graph-grid-quarter' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-v telemetry-graph-grid-half' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-v telemetry-graph-grid-three-quarter' }),
    el('span', { class: 'telemetry-graph-grid-line telemetry-graph-grid-v telemetry-graph-grid-right' }),
  ]);
  const axisRail = el('div', { class: 'telemetry-graph-axis-rail', 'aria-hidden': 'true' }, [yMax, yMin]);
  const surface = el('div', { class: 'telemetry-metric-graph-surface', 'aria-label': `${label} graph` }, [
    canvas,
    crosshair,
    tooltip,
    grid,
  ]);
  // Keep the plot surface at its existing size while giving the Y readouts a
  // dedicated rail immediately to its left. The rail is part of the graph
  // layout, so labels never paint over the line or the hover pill.
  const layout = el('div', { class: 'telemetry-metric-graph-layout' }, [axisRail, surface]);
  if (mon) {
    const graph: MetricGraphOverlay = {
      surface,
      canvas,
      tooltip,
      crosshair,
      yMax,
      yMin,
      pointerRatio: null,
    };
    mon.metricGraphs.set(seriesId, graph);
    const hide = (): void => {
      graph.pointerRatio = null;
      tooltip.hidden = true;
      crosshair.hidden = true;
    };
    surface.addEventListener('pointermove', (event) => {
      const rect = surface.getBoundingClientRect();
      if (rect.width <= 0) return;
      graph.pointerRatio = Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width));
      updateMetricGraphOverlay(seriesId);
    });
    surface.addEventListener('pointerleave', hide);
  }
  return layout;
}

function updateMetricGraphOverlay(seriesId: string, observed?: { min: number; max: number } | null): void {
  if (!mon) return;
  const graph = mon.metricGraphs.get(seriesId);
  if (!graph) return;
  const series = mon.series[seriesId] ?? [];
  const observedRange = observed === undefined ? seriesObservedRange(series) : observed;
  const range = monitoringGraphRangeForMax(seriesId, observedRange?.max, mon.graphCeilings.get(seriesId));
  if (!observedRange || !range) {
    graph.yMax.hidden = true;
    graph.yMin.hidden = true;
    graph.crosshair.hidden = true;
    graph.tooltip.hidden = true;
    return;
  }
  graph.yMax.textContent = graphRangeValue(seriesId, range.max);
  graph.yMin.textContent = graphRangeValue(seriesId, range.min);
  graph.yMax.hidden = false;
  graph.yMin.hidden = false;
  if (graph.pointerRatio === null || series.length === 0) return;
  // Hover the same downsampled points that drawMiniSeries paints. A full
  // history can contain samples that are not present in the Canvas polyline;
  // selecting one of those would place the crosshair beside the visible line.
  const points = graphDrawnPoints(series);
  const index = nearestSampleIndex(points, graph.pointerRatio);
  if (index < 0) return;
  const point = points[index];
  const rect = graph.surface.getBoundingClientRect();
  const width = graph.surface.clientWidth || rect.width;
  const height = graph.surface.clientHeight || rect.height;
  const position = graphSamplePosition(points, index, width, height, range);
  if (!position) return;
  const { x, y } = position;
  graph.crosshair.style.left = `${x}px`;
  graph.crosshair.hidden = false;
  graph.tooltip.textContent = graphRangeValue(seriesId, point.v);
  graph.tooltip.hidden = false;
  // Measure after updating the value so the compact text stays inside the
  // frame while switching sides of the crosshair at the horizontal midpoint.
  const textWidth = graph.tooltip.offsetWidth || 28;
  const textHeight = graph.tooltip.offsetHeight || 10;
  const tooltipPosition = clampGraphTooltipPosition(x, y, width, height, textWidth, textHeight);
  graph.tooltip.style.left = `${tooltipPosition.left}px`;
  graph.tooltip.style.top = `${tooltipPosition.top}px`;
}

/** Dashboard-style compact history strip for each readout row. */
function drawMiniSeries(canvas: HTMLCanvasElement, points: SeriesPoint[], seriesId: string, color: string, ceiling?: number): { min: number; max: number } | null {
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const w = Math.round(canvas.clientWidth);
  const h = Math.round(canvas.clientHeight);
  if (w <= 0 || h <= 0) return null;
  const previousLayout = miniCanvasLayouts.get(canvas);
  const pixelWidth = Math.max(1, Math.round(w * dpr));
  const pixelHeight = Math.max(1, Math.round(h * dpr));
  // Resizing a canvas clears its backing store and reallocates the bitmap.
  // The telemetry tick used to do that for every graph on every update,
  // which could visibly flash or tear when two adapter lanes arrived close
  // together. Resize only when layout or display density actually changed.
  if (!previousLayout
    || previousLayout.width !== w
    || previousLayout.height !== h
    || previousLayout.dpr !== dpr
    || canvas.width !== pixelWidth
    || canvas.height !== pixelHeight) {
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
    miniCanvasLayouts.set(canvas, { width: w, height: h, dpr });
  }
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  if (points.length === 0) return null;
  // The labels and line share the same metric-aware axis: utilization is
  // always 0..100 and every other metric starts at 0 and ends at its largest
  // reported value. The observed range is returned separately so the
  // existing Min/Max readout below the graph remains useful.
  const range = seriesObservedRange(points);
  const axisRange = monitoringGraphRangeForMax(seriesId, range?.max, ceiling);
  if (!range || !axisRange) return null;
  const { min, max } = axisRange;
  const span = Math.max(0.001, max - min);
  const drawn = graphDrawnPoints(points);
  const timeSpan = Math.max(0.001, drawn[drawn.length - 1].t - drawn[0].t);
  const x = (point: SeriesPoint): number => drawn.length <= 1
    ? w / 2
    : ((point.t - drawn[0].t) / timeSpan) * (w - 4) + 2;
  // Reserve the lower strip for the hover time label. Keep this coordinate
  // system in lockstep with updateMetricGraphOverlay so the crosshair and
  // pill remain attached to the rendered line after a resize.
  const y = (value: number): number => h - MONITORING_GRAPH_PLOT_BOTTOM_PX
    - ((value - min) / span) * monitoringGraphPlotHeight(h);
  ctx.beginPath();
  drawn.forEach((point, index) => {
    const px = x(point);
    const py = y(point.v);
    if (index === 0) ctx.moveTo(px, py);
    else ctx.lineTo(px, py);
  });
  ctx.strokeStyle = color;
  ctx.lineWidth = 1.75;
  ctx.lineJoin = 'round';
  ctx.lineCap = 'round';
  ctx.stroke();
  return range;
}

async function pollFps(): Promise<void> {
  // Decoupled from the Monitoring page mount: the renderer-wide poll runs on
  // every page so the boot-level monitor log and the overlay-settings preview
  // always read a fresh sample. Device 0 is the safe placeholder when no
  // monitoring context has mounted yet (native fps-poll ignores the device).
  let sample: FpsSample | null = null;
  try {
    sample = await api.fpsPoll(mon?.deviceId ?? 0);
  } catch {
    sample = null;
  }
  // M4-D2 (§10): the log-to-file sender reads the latest FPS through the
  // shared module - the log line carries the best-effort fps even when the
  // Monitoring page is not the current page (the BOOT-level subscription
  // does the logging).
  setLatestFpsSample(sample as unknown as Record<string, unknown> | null);
}

/** Start the renderer-wide 1 s FPS poll once (module import, not page mount). */
function startGlobalFpsPoll(): void {
  if (fpsPollStarted) return;
  if (typeof window === 'undefined' || !window.arcPower) return;
  fpsPollStarted = true;
  window.setInterval(() => void pollFps(), FPS_POLL_MS);
  void pollFps();
}

startGlobalFpsPoll();

export const monitoringPage: Page = {
  id: 'monitoring',

  render(container: HTMLElement, ctx: PageContext) {
    const s = ctx.store.get();
    mon = {
      deviceId: defaultFpsDevice(s)?.id ?? null,
      series: {},
      dirtySeries: new Set(),
      fullRedrawPending: false,
      metricCanvases: new Map(),
      graphCeilings: new Map(),
      rangeNodes: new Map(),
      metricGraphs: new Map(),
      metricBindings: [],
    };

    // M9: the old #/overlay hash + the Settings-button path arrive with the
    // overlay view requested (the consumeFanViewRequest twin - the Tuning
    // pattern); the view persists per render (module state, default
    // 'monitoring').
    if (consumeOverlayViewRequest()) monView = 'overlay';

    clear(container);
    let monViewControl: SegmentedControl<'monitoring' | 'overlay'> | null = null;
    const monViewControlLocal = createSegmentedControl<'monitoring' | 'overlay'>({
      value: monView,
      ariaLabel: 'Monitoring view',
      rootClass: 'oc-mode-toggle mon-view-toggle',
      buttonClass: 'oc-mode-btn mon-view-btn',
      datasetName: 'view',
      noLabelSpan: true,
      noButtonAriaLabel: true,
      noButtonTitle: true,
      options: [
        { value: 'monitoring', label: 'Monitoring' },
        { value: 'overlay', label: 'Overlay' },
      ],
      onChange: (view) => setMonView(view),
    });
    monViewControl = monViewControlLocal;
    const viewToggle = el('div', { class: 'mon-view-toggle-row' }, [
      el('div', { class: 'oc-mode-col' }, [
        el('span', { class: 'oc-mode-label', text: 'VIEW' }),
        monViewControlLocal.element,
      ]),
    ]);
    const heroLabel = el('span', { class: 'arc-hero-label', text: monView === 'overlay' ? 'IN-GAME HUD' : 'LIVE TELEMETRY' });
    const heroValue = el('span', { class: 'arc-hero-value', text: monView === 'overlay' ? 'Display and appearance' : 'System and GPU metrics' });
    const monitoringSubtitle = monView === 'overlay'
      ? 'Enable the in-game HUD, then pick the stats, colors, size, position, and hotkey.'
      : `Live values and ${TELEMETRY_HISTORY_WINDOW_LABEL} rolling graphs from the GPU.`;
    // UI package 2: the Overlay sub-view no longer renders a second hero;
    // its live HUD status pill mounts into this hero-side slot instead.
    const overlayStatusHost = el('div', { class: 'overlay-status-host' });
    const monitoringHero = pageHero({
      kicker: monView === 'overlay' ? 'OVERLAY CONTROLS' : 'SYSTEM MONITORING',
      title: monView === 'overlay' ? 'Overlay' : 'Monitoring',
      subtitle: monitoringSubtitle,
      heroClass: 'arc-page-hero monitoring-page-hero',
      sideClass: 'arc-page-hero-side',
      side: [heroLabel, heroValue, overlayStatusHost],
    });
    // The view switch mutates the hero copy in place (see setMonView
    // below), so re-acquire the nodes pageHero built for the copy column.
    const pageKicker = monitoringHero.querySelector<HTMLElement>('.arc-section-kicker')!;
    const pageTitle = monitoringHero.querySelector<HTMLElement>('.page-title')!;
    const pageSubtitle = monitoringHero.querySelector<HTMLParagraphElement>('.page-subtitle')!;
    const pageShell = el('div', { class: 'arc-page-shell monitoring-page-shell' }, [
      monitoringHero,
      el('div', { class: 'arc-page-toolbar' }, [viewToggle]),
    ]);
    viewContainer = el('div', { class: 'mon-view' });
    pageShell.append(viewContainer);
    container.append(pageShell);
    // M9: the view switch re-renders ONLY the sub-view container - the
    // telemetry series (module-level mon.series) survive the round trip,
    // and every monitoring-view rebuild re-registers the metric canvases
    // (the S2 contract in renderMonitoringView).
    const renderMonView = (): void => {
      if (!viewContainer) return;
      if (monView === 'overlay') {
        clearMonitoringGraphBindings();
        renderOverlaySettings(viewContainer, ctx, overlayStatusHost);
        return;
      }
      clearOverlayHeroStatus();
      renderMonitoringView(viewContainer, ctx);
    };
    const setMonView = (v: 'monitoring' | 'overlay'): void => {
      if (monView === v) return;
      monView = v;
      pageKicker.textContent = monView === 'overlay' ? 'OVERLAY CONTROLS' : 'SYSTEM MONITORING';
      pageTitle.textContent = monView === 'overlay' ? 'Overlay' : 'Monitoring';
      heroLabel.textContent = monView === 'overlay' ? 'IN-GAME HUD' : 'LIVE TELEMETRY';
      heroValue.textContent = monView === 'overlay' ? 'Display and appearance' : 'System and GPU metrics';
      const monitoringSubtitleText = monView === 'overlay'
        ? 'Enable the in-game HUD, then pick the stats, colors, size, position, and hotkey.'
        : `Live values and ${TELEMETRY_HISTORY_WINDOW_LABEL} rolling graphs from the GPU.`;
      pageSubtitle.textContent = monitoringSubtitleText;
      pageSubtitle.title = monitoringSubtitleText;
      renderMonView();
      monViewControl?.setValue(monView);
    };
    renderMonView();

    redrawAll();
  },

  // M2b review F4: the router calls this on navigation away. The renderer-wide
  // FPS poll deliberately keeps running; only Monitoring's DOM/graph work stops.
  leave() {
    clearMonitoringGraphBindings();
    clearOverlayHeroStatus();
    viewContainer = null;
    mon = null;
  },

  onUpdate(container: HTMLElement, ctx: PageContext) {
    if (!mon) return;
    const state = ctx.store.get();
    refreshMonitoringGraphCeilings(state);
    const stabilityPanel = container.querySelector<HTMLElement>('[data-stability-lab]');
    if (stabilityPanel) updateStabilityLabPanel(stabilityPanel, state);
    const telemetryDevices: Array<DeviceInfo | null> = state.devices.length > 0 ? state.devices : [null];
    for (const device of telemetryDevices) {
      const sample = device ? sampleForDevice(state, device) : systemSample(state);
      const now = sample?.t ?? Date.now();
      const t = now > 10_000_000_000 ? now / 1000 : now;
      const key = device ? deviceKeyOf(device) : 'vendor';
      pushMetricSeries(gpuGraphKey(key, 'util'), t, sample?.utilPct ?? sample?.gpuUtilPct ?? undefined);
      pushMetricSeries(gpuGraphKey(key, 'clock'), t, sample?.gpuClockMhz);
      pushMetricSeries(gpuGraphKey(key, 'voltage'), t, sample?.gpuVoltageV);
      pushMetricSeries(gpuGraphKey(key, 'temp'), t, sample?.tempC);
      pushMetricSeries(gpuGraphKey(key, 'power'), t, sample?.powerW);
      pushMetricSeries(gpuGraphKey(key, 'fan'), t, sample?.fanRpm?.[0]);
      pushMetricSeries(gpuGraphKey(key, 'vram'), t, sample?.gpuMemUsedBytes === null || sample?.gpuMemUsedBytes === undefined
        ? undefined
        : sample.gpuMemUsedBytes / 1e9);
      pushMetricSeries(gpuGraphKey(key, 'mem-clock'), t, sample?.memClockMhz);
      pushMetricSeries(gpuGraphKey(key, 'vram-temp'), t, sample?.vramTempC);
    }
    const sample = systemSample(state);
    const now = sample?.t ?? Date.now();
    const t = now > 10_000_000_000 ? now / 1000 : now;
    pushMetricSeries(systemGraphKey('cpu-util'), t, sample?.cpuUtilPct ?? undefined);
    pushMetricSeries(systemGraphKey('cpu-clock'), t, sample?.cpuFreqMhz ?? undefined);
    pushMetricSeries(systemGraphKey('cpu-temp'), t, sample?.cpuTempC ?? undefined);
    pushMetricSeries(systemGraphKey('cpu-power'), t, sample?.cpuPowerW ?? undefined);
    pushMetricSeries(systemGraphKey('ram-used'), t, sample?.memoryUsedBytes === null || sample?.memoryUsedBytes === undefined
      ? undefined
      : sample.memoryUsedBytes / 1e9);
    pushMetricSeries(systemGraphKey('ram-capacity'), t, state.sysinfo?.ram.totalBytes === null || state.sysinfo?.ram.totalBytes === undefined
      ? undefined
      : state.sysinfo.ram.totalBytes / 1e9);
    updateMetricBindings(state);
    redrawAll();
  },
};

/** M9: the monitoring sub-view build. Every rebuild re-registers the live
 *  metric canvases so navigation never leaves detached controls receiving
 *  updates. */
function telemetryPanel(
  key: string,
  title: string,
  badge: string,
  bodyChildren: HTMLElement[],
  open = true,
  id?: string,
): HTMLElement {
  const body = el('div', { class: 'telemetry-panel-body' }, [
    el('div', { class: 'telemetry-metric-grid' }, bodyChildren),
  ]);
  body.hidden = !open;
  const head = el('button', {
    class: 'telemetry-panel-head',
    type: 'button',
    'aria-expanded': String(open),
    onClick: () => {
      const nextOpen = body.hidden;
      body.hidden = !nextOpen;
      head.setAttribute('aria-expanded', String(nextOpen));
      head.querySelector('.telemetry-panel-chevron')!.textContent = nextOpen ? '▾' : '▸';
    },
  }, [
    el('span', { class: 'telemetry-panel-chevron', text: open ? '▾' : '▸' }),
    el('span', { class: 'telemetry-panel-title', text: title }),
    el('span', { class: 'telemetry-panel-badge', text: badge }),
  ]);
  return el('section', { class: 'card telemetry-panel', id, dataset: { telemetryPanel: key } }, [head, body]);
}

interface TrackingEntry {
  label: string;
  metricId: string;
}

function trackingGroup(key: string, title: string, subtitle: string, entries: TrackingEntry[]): HTMLElement {
  const body = el('div', { class: 'telemetry-tracking-options', hidden: true });
  const chevron = el('span', { class: 'telemetry-tracking-chevron', text: '▸' });
  const head = el('button', {
    class: 'telemetry-tracking-group-head',
    type: 'button',
    'aria-expanded': 'false',
    onClick: () => {
      const open = body.hidden;
      body.hidden = !open;
      head.setAttribute('aria-expanded', String(open));
      chevron.textContent = open ? '▾' : '▸';
    },
  }, [
    chevron,
    el('span', { class: 'telemetry-tracking-group-copy' }, [
      el('strong', { text: title }),
      el('small', { text: subtitle }),
    ]),
    el('span', { class: 'telemetry-tracking-count', text: `${entries.length}` }),
  ]);
  for (const entry of entries) {
    const isEnabled = getMonitorLogMetrics().includes(entry.metricId);
    const toggle = el('button', {
      class: `telemetry-tracking-toggle${isEnabled ? ' active' : ''}`,
      type: 'button',
      'aria-pressed': String(isEnabled),
      dataset: { logMetric: entry.metricId },
      title: `Include ${entry.label} in the log file`,
      onClick: async () => {
        const nextEnabled = !getMonitorLogMetrics().includes(entry.metricId);
        const next = getMonitorLogMetrics().filter((metric) => metric !== entry.metricId);
        if (nextEnabled) next.push(entry.metricId);
        toggle.disabled = true;
        try {
          await api.profilesSettingsSave({ monitorLogMetrics: next });
          setMonitorLogMetrics(next);
          document.querySelectorAll<HTMLButtonElement>('[data-log-metric]').forEach((button) => {
            if (button.dataset.logMetric !== entry.metricId) return;
            button.classList.toggle('active', nextEnabled);
            button.setAttribute('aria-pressed', String(nextEnabled));
            const state = button.querySelector('.telemetry-tracking-toggle-state');
            if (state) state.textContent = nextEnabled ? 'On' : 'Off';
          });
        } catch {
          // Keep the previous persisted selection when the settings write fails.
        } finally {
          toggle.disabled = false;
        }
      },
    }, [
      el('span', { class: 'telemetry-tracking-option-label', text: entry.label }),
      el('span', { class: 'telemetry-tracking-toggle-state', text: isEnabled ? 'On' : 'Off' }),
    ]);
    body.append(el('div', { class: 'telemetry-tracking-option' }, [el('span', { class: 'telemetry-tracking-option-mark', text: '•' }), el('span', { class: 'telemetry-tracking-option-copy' }, [el('span', { text: entry.label })]), toggle]));
  }
  return el('section', { class: 'telemetry-tracking-group', dataset: { trackingGroup: key } }, [head, body]);
}

function renderTrackingPanel(state: AppState): HTMLElement {
  if (!mon) return el('aside', { class: 'card telemetry-tracking-card' });
  const byCategory = new Map<string, TrackingEntry[]>();
  const add = (category: string, label: string, metricId: string): void => {
    const list = byCategory.get(category) ?? [];
    if (!list.some((entry) => entry.metricId === metricId)) list.push({ label, metricId });
    byCategory.set(category, list);
  };
  mon.metricBindings.forEach((binding) => add(binding.category, binding.label, binding.logMetricId));
  // FPS log metrics are static now that the FPS card is gone: same ids/labels
  // as the former tiles, so monitorLogMetrics persistence and log columns
  // seeded by older settings load unchanged.
  add('fps', 'Frame rate', 'fps');
  add('fps', 'Frame time', 'frame-time');
  add('fps', 'Average', 'fps-average');
  add('fps', '1% low', 'fps-1-low');
  add('fps', '0.1% low', 'fps-0.1-low');
  add('fps', 'P99', 'fps-p99');
  const groups: Array<{ key: string; title: string; subtitle: string }> = [
    { key: 'fps', title: 'FPS', subtitle: 'Frame pacing' },
    { key: 'cpu', title: 'CPU', subtitle: 'Processor' },
    { key: 'system-memory', title: 'System Memory', subtitle: 'RAM' },
  ];
  const gpuOrder = dashboardGpuOrder(state.devices, state.deviceId);
  gpuOrder.devices.forEach((device, index) => {
    const label = gpuSectionLabel(index, gpuOrder.count);
    const badge = shortGpuName(device);
    groups.push({ key: `gpu-${device.id}`, title: label, subtitle: badge });
    groups.push({ key: `gpu-memory-${device.id}`, title: `${label} Memory`, subtitle: badge });
  });
  if (gpuOrder.count === 0 && state.osGpu) {
    const badge = shortGpuNameFromName(state.osGpu.name);
    groups.push({ key: 'gpu-vendor', title: 'GPU', subtitle: badge });
    groups.push({ key: 'gpu-memory-vendor', title: 'GPU Memory', subtitle: badge });
  }
  const groupNodes = groups
    .map((group) => ({ group, entries: byCategory.get(group.key) ?? [] }))
    .filter(({ entries }) => entries.length > 0)
    .map(({ group, entries }) => trackingGroup(group.key, group.title, group.subtitle, entries));

  const badge = el('span', { class: 'telemetry-tracking-live', text: getMonitorLogToFile() ? 'Logging' : 'Ready' });
  const logButton = el('button', {
    class: 'btn btn-primary telemetry-log-button',
    type: 'button',
    text: getMonitorLogToFile() ? 'Stop logging' : 'Start logging',
    onClick: async () => {
      const next = !getMonitorLogToFile();
      logButton.disabled = true;
      try {
        await api.profilesSettingsSave({ monitorLogToFile: next });
        setMonitorLogToFile(next);
        logButton.textContent = next ? 'Stop logging' : 'Start logging';
        badge.textContent = next ? 'Logging' : 'Ready';
        if (next) toast('success', 'Started logging to file.', effectiveMonitorLogPath());
        else toast('info', 'Stopped logging to file.', effectiveMonitorLogPath());
      } catch (err) {
        logButton.textContent = 'Logging unavailable';
        toast('error', 'Could not change the log to file setting.', err instanceof Error ? err.message : String(err));
      } finally {
        logButton.disabled = false;
      }
    },
  });
  const initialLogPath = effectiveMonitorLogPath();
  const pathValue = el('span', {
    class: 'telemetry-monitor-log-path-value',
    title: initialLogPath,
    text: initialLogPath,
    dataset: { monitorLogPath: '' },
  });
  const refreshLogPath = (): void => {
    const path = effectiveMonitorLogPath();
    pathValue.textContent = path;
    pathValue.title = path;
  };
  const changeButton = el('button', {
    class: 'btn telemetry-monitor-log-change',
    type: 'button',
    text: 'Change\u2026',
    onClick: async () => {
      changeButton.disabled = true;
      try {
        const result = await api.monitorLogChooseFolder();
        if (!result || result.canceled || !result.dir) return;
        await api.profilesSettingsSave({ monitorLogDir: result.dir });
        setMonitorLogDir(result.dir);
        refreshLogPath();
        toast('info', 'Log folder changed', effectiveMonitorLogPath());
      } catch (err) {
        toast('error', 'Could not change the log folder.', err instanceof Error ? err.message : String(err));
      } finally {
        changeButton.disabled = false;
      }
    },
  });
  const list = el('div', { class: 'telemetry-tracking-list' }, groupNodes);
  return el('aside', { class: 'card arc-surface-card telemetry-tracking-card', dataset: { logCard: 'true' } }, [
    el('div', { class: 'telemetry-tracking-heading' }, [
      el('div', {}, [el('h2', { class: 'card-title', text: 'Log to file' }), el('p', { class: 'card-note', text: 'Pick the metrics written to the telemetry log.' })]),
      badge,
    ]),
    logButton,
    el('div', { class: 'telemetry-monitor-log-path-row' }, [
      el('span', { class: 'telemetry-monitor-log-path-label', text: 'Log folder' }),
      pathValue,
      changeButton,
    ]),
    el('div', { class: 'telemetry-sampling-row' }, [
      el('span', { text: 'Sampling interval' }),
      el('strong', { text: `${(TELEMETRY_POLL_MS_DEFAULT / 1000).toFixed(1)} s` }),
    ]),
    el('div', { class: 'telemetry-tracking-label', text: 'Metrics to log' }),
    list,
  ]);
}

function stabilityThresholdText(thresholds: StabilityThreshold[] | null | undefined): string {
  return (thresholds ?? []).map(({ metric, value, limit }) => {
    const label = metric === 'tempC' ? 'GPU temp' : metric === 'powerW' ? 'Power' : metric;
    const unit = metric === 'tempC' ? '°C' : metric === 'powerW' ? 'W' : '';
    const observed = Number.isInteger(value) ? String(value) : Number(value).toFixed(1);
    const threshold = Number.isInteger(limit) ? String(limit) : Number(limit).toFixed(1);
    return `${label} ${observed}${unit ? ` ${unit}` : ''} > ${threshold}${unit ? ` ${unit}` : ''}`;
  }).join(' · ');
}

function stabilityThresholdFallbackText(
  fallbacks: string[] | null | undefined,
  limits: { powerW?: number; currentTempC?: number } | null | undefined,
): string {
  return (fallbacks ?? []).map((metric) => {
    if (metric === 'powerW') return `Fallback power threshold ${limits?.powerW ?? '-'} W`;
    if (metric === 'currentTempC') return `Fallback GPU temperature threshold ${limits?.currentTempC ?? '-'} °C`;
    return `Fallback ${metric} threshold`;
  }).join(' · ');
}

function stressMetricText(value: number | null | undefined): string {
  return Number.isFinite(value) ? Math.round(Number(value)).toLocaleString('en-US') : '-';
}

/**
 * NEW WHEA records during this run. The status carries the monitor's lifetime
 * total; only the delta since the run started is evidence.
 */
function stabilityWheaDelta(run: StabilityRunStatus | null | undefined): number {
  const total = Number(run?.whea?.errorCount ?? 0);
  const baseline = Number(run?.whea?.baselineErrorCount ?? 0);
  if (!Number.isFinite(total)) return 0;
  if (!Number.isFinite(baseline)) return total;
  return Math.max(0, total - baseline);
}

/** Describe only an actually sampled WHEA lane as clean. */
export function stabilityPassedWheaDetail(whea: Partial<NonNullable<StabilityRunStatus['whea']>> | null | undefined, warning?: StabilityRunStatus['wheaWarning']): string {
  if (whea?.checked !== true || whea.available == null) return 'WHEA: not sampled';
  if (!whea.available) return `WHEA: ${whea.error ?? 'check unavailable'}`;
  const count = typeof whea.errorCount === 'number' && Number.isFinite(whea.errorCount)
    ? whea.errorCount : whea.records;
  if (typeof count !== 'number' || !Number.isFinite(count) || count < 0) return 'WHEA: not sampled';
  const baseline = whea.baselineErrorCount ?? 0;
  if (count > baseline) return `WHEA reported ${count - baseline} new error${count - baseline === 1 ? '' : 's'} during the run`;
  const baselineCopy = baseline > 0 ? `WHEA: no new errors (${count} pre-existing)` : null;
  if (warning || whea.coverage?.continuous !== true) {
    const details = [warning?.stage, warning?.reasonCode].filter(Boolean).join(': ');
    const coverageCopy = warning || whea.coverage?.continuous === false
      ? 'WHEA: not sampled for part of the run'
      : 'WHEA: sampling coverage unknown';
    return [baselineCopy, coverageCopy + (details ? ` (${details})` : '')].filter(Boolean).join(' - ');
  }
  return baselineCopy ?? 'WHEA: no errors during the run';
}

/**
 * The verdict for an aborted Stability run. A bare "Aborted" hid which safety
 * check fired, so every native abort reason gets explicit text.
 */
function stabilityAbortVerdict(run: StabilityRunStatus | null | undefined): string {
  const reason = run?.abortReason ?? null;
  // Reason copy only: the revert sentence is rendered ONCE, by the adjacent
  // data-stability-revert row (which carries the error severity).
  if (reason === 'gpu-temperature') return `Aborted - GPU ${stressMetricText(run?.abortDetails?.temperatureC)} °C`;
  if (reason === 'whea') {
    // The run delta, never the monitor's lifetime total.
    const delta = Number(run?.abortDetails?.wheaDelta ?? stabilityWheaDelta(run));
    return `Aborted - WHEA error (${stressMetricText(Number.isFinite(delta) ? delta : stabilityWheaDelta(run))} during the run)`;
  }
  if (reason === 'tdr') {
    const count = Number(run?.tdrCount ?? 0);
    return `Aborted - GPU hang/TDR (${count > 0 ? `${count} event${count === 1 ? '' : 's'}` : 'device removed'})`;
  }
  if (reason === 'artifact-error') {
    const errors = Number(run?.artifactErrorCount ?? 0);
    const checks = Number(run?.artifactChecks ?? 0);
    const mismatch = `${errors} mismatch${errors === 1 ? '' : 'es'}`;
    return `Aborted - Artifact readback ${mismatch}${checks > 0 ? ` of ${checks} check${checks === 1 ? '' : 's'}` : ''}`;
  }
  if (reason === 'workload-error') return 'Aborted - Stress workload error';
  if (reason === 'workload-hung') return STABILITY_ABORT_REASON_COPY['workload-hung'];
  if (reason === 'workload-stalled') return STABILITY_ABORT_REASON_COPY['workload-stalled'];
  if (reason === 'tdr-policy-unsafe') return STABILITY_ABORT_REASON_COPY['tdr-policy-unsafe'];
  if (reason) return stabilityAbortReasonCopy(reason);
  return 'Aborted';
}

function stressVramText(bytes: number | null | undefined): string {
  return Number.isFinite(bytes) ? (Number(bytes) / 1e9).toFixed(1) : '-';
}

function stressVramAllocationText(bytes: number | null | undefined, roundDown: boolean): string {
  if (!Number.isFinite(bytes)) return '-';
  const gigabytes = Number(bytes) / 1e9;
  return (roundDown ? Math.floor(gigabytes * 10) / 10 : gigabytes).toFixed(1);
}

function stressVramTargetText(bytes: number | null | undefined): string {
  if (!Number.isFinite(bytes)) return '-';
  const gigabytes = Number(bytes) / 1e9;
  return Number.isInteger(gigabytes) ? String(gigabytes) : gigabytes.toFixed(1);
}

function stressMetricFill(key: string, value: number | null | undefined, limits: Record<string, number>): number {
  if (!Number.isFinite(value)) return 0;
  const limit = Number(limits[key]);
  if (!Number.isFinite(limit) || limit <= 0) return 0;
  return Math.max(0, Math.min(100, (Number(value) / limit) * 100));
}

function stressDurationText(seconds: number): string {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

function renderStabilityStressDialog(): HTMLElement {
  const metric = (label: string, key: string, unit: string, meter = false) => el('div', {
    class: 'sd-stat',
    dataset: { stabilityStressStat: key, stabilityStressMeter: meter ? 'true' : 'false' },
  }, [
    el('span', { class: 'sd-label', text: label }),
    el('span', { class: 'sd-value is-empty', dataset: { stabilityStressValue: key } }, [
      el('b', { class: 'sd-num', text: '-' }),
      el('small', { class: 'sd-unit', text: unit }),
      key === 'vramUsedBytes' ? el('small', { class: 'sd-cap', dataset: { stabilityStressCap: 'true' }, hidden: true }) : null,
    ]),
  ]);
  const metricGroup = (title: string, className: string, metrics: HTMLElement[]) => el('section', {
    class: `sd-group ${className}`.trim(),
  }, [
    el('h3', { class: 'sd-group-label', text: title }),
    el('div', { class: `sd-stats sd-stats-${metrics.length}` }, metrics),
  ]);
  const dialog = el('section', {
    class: 'modal stress-dialog',
    role: 'dialog',
    'aria-modal': 'false',
    'aria-label': 'Arc Power stability test',
    hidden: true,
    dataset: { stabilityStressDialog: 'true', dismissed: 'false' },
  }, [
    el('header', { class: 'sd-head' }, [
      el('div', {}, [
        el('h2', { class: 'sd-title', text: STABILITY_TEST_NAME }),
        el('p', { class: 'sd-device', dataset: { stabilityStressDevice: 'true' }, text: 'Selected GPU' }),
      ]),
      el('button', { class: 'sd-close', type: 'button', title: 'Close', 'aria-label': 'Close stability test', dataset: { stabilityStressClose: 'true' }, text: '×' }),
    ]),
    el('div', { class: 'sd-status', dataset: { stabilityStressStatus: 'true', outcome: 'ready' } }, [
      el('span', { class: 'status-dot status-unknown', dataset: { stabilityStressDot: 'true' } }),
      el('span', { class: 'sd-verdict', dataset: { stabilityStressVerdict: 'true' }, text: 'Ready' }),
      el('span', { class: 'sd-status-sep' }),
      el('span', { class: 'sd-status-detail', dataset: { stabilityStressDetail: 'true' }, text: 'WHEA: not started' }),
      el('span', { class: 'stability-revert-line', dataset: { stabilityRevert: 'true' }, hidden: true }),
      el('span', { class: 'sd-status-time', dataset: { stabilityStressTime: 'true' }, hidden: true }),
    ]),
    el('div', { class: 'sd-body' }, [
      el('div', { class: 'sd-row-split' }, [
        metricGroup('GPU', '', [
          metric('Core clock', 'gpuClockMhz', 'MHz'),
          metric('Utilization', 'gpuUtilPct', '%', true),
        ]),
        metricGroup('Memory', 'sd-group-divided', [
          metric('VRAM clock', 'vramClockMhz', 'MHz'),
          metric('VRAM load', 'vramUsedBytes', 'GB', true),
        ]),
      ]),
      el('div', { class: 'sd-body-divider' }),
      metricGroup('Power & cooling', '', [
        metric('Power', 'powerW', 'W'),
        metric('Fan', 'fanRpm', 'RPM'),
        metric('GPU temp', 'currentTempC', '°C'),
        metric('VRAM temp', 'vramTempC', '°C'),
      ]),
      el('p', { class: 'sd-note', dataset: { stabilityStressParams: 'true' } }),
      el('p', { class: 'sd-note', dataset: { stabilityStressNote: 'true' } }),
      el('p', { class: 'sd-note', dataset: { stabilityStressTdrPolicy: 'true' }, hidden: true }),
    ]),
    el('footer', { class: 'sd-foot' }, [
      el('div', { class: 'sd-foot-info', dataset: { stabilityStressFootInfo: 'true' } }, [
        el('label', { class: 'sd-field', dataset: { stabilityStressDurationField: 'true' } }, [
          el('span', { class: 'sd-field-label', text: 'Duration' }),
          buildDropdown('30', [
            { value: '30', label: '0:30' },
            { value: '60', label: '1:00' },
            { value: '300', label: '5:00' },
            { value: '600', label: '10:00' },
          ], {
            className: 'sd-select',
            ariaLabel: 'Test duration',
            dataset: { stabilityStressDuration: 'true' },
          }),
        ]),
        el('span', { class: 'sd-foot-text', dataset: { stabilityStressFootText: 'true' }, hidden: true }),
      ]),
      el('div', { class: 'sd-foot-actions' }, [
        el('button', { class: 'btn btn-primary', type: 'button', dataset: { stabilityStressAction: 'true' }, text: 'Start stability test' }),
      ]),
    ]),
  ]);
  return dialog;
}

function updateStabilityStressDialog(root: HTMLElement, state: AppState): void {
  const dialog = root.querySelector<HTMLElement>('[data-stability-stress-dialog]');
  const run = state.stabilityRun;
  if (!dialog) return;
  const active = run?.state === 'running';
  // A retained run in the app store must not open this dialog just because
  // Monitoring was entered or refreshed. Each rendered dialog starts closed;
  // the explicit Start Test action opts this instance in.
  if (dialog.dataset.requested !== 'true') { dialog.hidden = true; return; }
  // The dialog node is rebuilt on every tab entry. Reapply the dismissal to
  // the same completed run before rendering its result so navigation cannot
  // reopen a test the user already closed.
  if (run && dismissedStabilityRunId === run.runId && !active) {
    dialog.dataset.dismissed = 'true';
    dialog.hidden = true;
    return;
  }
  if (dialog.dataset.dismissed === 'true' && !active) { dialog.hidden = true; return; }
  dialog.hidden = false;
  const action = dialog.querySelector<HTMLButtonElement>('[data-stability-stress-action]');
  const close = dialog.querySelector<HTMLButtonElement>('[data-stability-stress-close]');
  const durationField = dialog.querySelector<HTMLElement>('[data-stability-stress-duration-field]');
  const durationSelect = dialog.querySelector<DropdownElement>('[data-stability-stress-duration]');
  const footText = dialog.querySelector<HTMLElement>('[data-stability-stress-foot-text]');
  const status = dialog.querySelector<HTMLElement>('[data-stability-stress-status]');
  const dot = dialog.querySelector<HTMLElement>('[data-stability-stress-dot]');
  const verdictNode = dialog.querySelector<HTMLElement>('[data-stability-stress-verdict]');
  const detailNode = dialog.querySelector<HTMLElement>('[data-stability-stress-detail]');
  const timeNode = dialog.querySelector<HTMLElement>('[data-stability-stress-time]');
  const note = dialog.querySelector<HTMLElement>('[data-stability-stress-note]');
  const tdrPolicyNode = dialog.querySelector<HTMLElement>('[data-stability-stress-tdr-policy]');
  const statusSeparator = dialog.querySelector<HTMLElement>('.sd-status-sep');
  const select = root.querySelector<DropdownElement>('.stability-lab-device');
  const durationInput = root.querySelector<HTMLInputElement>('.stability-lab-duration');
  const selectedDevice = state.devices.find((device) => (device.deviceKey ?? deviceHardwareKey(device)) === select?.value)
    ?? state.devices.find((device) => device.id === state.deviceId)
    ?? state.devices[0]
    ?? null;
  const targetName = run?.target?.name ?? selectedDevice?.name ?? 'Selected GPU';
  const device = dialog.querySelector<HTMLElement>('[data-stability-stress-device]');
  if (device) device.textContent = targetName;

  // The same parameter line as the panel, from the run's REAL values once one
  // exists - otherwise from the configuration about to be sent.
  const paramsNode = dialog.querySelector<HTMLElement>('[data-stability-stress-params]');
  if (paramsNode) {
    const configuredLoad = root.querySelector<DropdownElement>('.stability-lab-load-profile')?.value;
    const configuredCadence = Number(root.querySelector<HTMLInputElement>('.stability-lab-cadence')?.value);
    paramsNode.textContent = run
      ? stabilityTestSummary({ durationSec: run.effectiveDurationSec, loadProfile: run.loadProfile ?? null, cadenceMs: run.effectiveCadenceMs })
      : stabilityTestSummary({
        durationSec: Number(durationInput?.value ?? durationSelect?.value ?? 30),
        loadProfile: (configuredLoad || null) as StabilityLoadProfile | null,
        cadenceMs: configuredCadence,
      });
  }

  const metrics = run?.metrics ?? null;
  const telemetryUnavailable = run?.telemetryStatus === 'unavailable';
  const allocationTarget = run?.vramTargetBytes;
  const allocationAchieved = run?.vramAllocatedBytes;
  const partialAllocation = run?.vramAllocationComplete === false || run?.workloadStatus === 'partial';
  const hasVramAllocation = Number.isFinite(allocationTarget) && Number(allocationTarget) > 0
    && Number.isFinite(allocationAchieved);
  const rawValues: Record<string, number | null | undefined> = {
    gpuClockMhz: metrics?.gpuClockMhz,
    vramClockMhz: metrics?.vramClockMhz,
    powerW: metrics?.powerW,
    fanRpm: metrics?.fanRpm,
    vramTempC: metrics?.vramTempC,
    currentTempC: metrics?.currentTempC,
    gpuUtilPct: telemetryUnavailable ? null : metrics?.gpuUtilPct,
    vramUsedBytes: metrics?.vramUsedBytes,
  };
  const fallbackLimits: Record<string, number> = {
    gpuClockMhz: 3000,
    vramClockMhz: 3000,
    powerW: 252,
    fanRpm: 3000,
    vramTempC: 100,
    currentTempC: 90,
    gpuUtilPct: 100,
    vramUsedBytes: selectedDevice?.vramBytes ?? (8 * 1024 * 1024 * 1024),
  };
  const limits: Record<string, number> = { ...fallbackLimits, ...(run?.limits ?? {}) };
  const duration = run?.effectiveDurationSec ?? Number(durationInput?.value ?? 30);
  const startMs = run?.startedAt ? Date.parse(run.startedAt) : NaN;
  const endMs = run?.endedAt ? Date.parse(run.endedAt) : Date.now();
  const elapsed = run && Number.isFinite(startMs) ? Math.max(0, Math.floor((endMs - startMs) / 1000)) : 0;
  const remaining = Math.max(0, duration - elapsed);
  const whea = run?.whea;
  const tdrPolicy = run?.tdrPolicy ?? null;
  // NEW records during this run: the monitor total alone would fail every
  // test on a machine with a pre-existing WHEA record.
  const wheaCount = stabilityWheaDelta(run);
  const outcome = run?.outcome;
  // A run id the host no longer tracks has no verdict to show: without this
  // branch the dialog rendered the last report's outcome as if it were this
  // run's result.
  const unknownRun = run?.state === 'unknown';
  const mappedOutcome = run && !unknownRun
    ? stabilityDialogOutcome(outcome, run.sampleCount, run.thresholdBreaches ?? 0)
    : 'unavailable';
  const breachOrder = ['vramTempC', 'currentTempC', 'powerW'];
  const breachedKey = breachOrder.find((key) => Number.isFinite(rawValues[key]) && Number(rawValues[key]) > limits[key]);
  const displayOutcome = !run ? 'ready'
    : active ? 'running'
      : unknownRun ? 'unknown'
      : outcome === 'aborted' ? 'aborted'
        : outcome === 'cancelled' ? 'cancelled'
          : wheaCount > 0 && mappedOutcome !== 'unavailable' ? 'failed'
            : mappedOutcome;

  if (status) status.dataset.outcome = displayOutcome;
  if (dot) {
    dot.className = `status-dot ${displayOutcome === 'passed' ? 'status-ok'
      : displayOutcome === 'aborted' || displayOutcome === 'failed' || displayOutcome === 'unavailable' ? 'status-error'
        : displayOutcome === 'warning' || displayOutcome === 'no-workload' ? 'status-warn'
          : displayOutcome === 'running' ? 'sd-dot-live' : 'status-unknown'}`;
  }
  // The revert line uses the SAME evidence as the verdict: the live run when
  // it exists, otherwise the saved report. A report-only abort with a failed
  // revert must not read bare, and a failed revert is error severity.
  const revertView = stabilityStressRevertView(run, state.stabilityReports.at(-1) ?? null);
  const revertNode = dialog.querySelector<HTMLElement>('[data-stability-revert]');
  if (revertNode) {
    const suffix = revertView.suffix.trim();
    revertNode.textContent = suffix;
    revertNode.hidden = suffix.length === 0;
    revertNode.dataset.severity = revertView.severity;
  }
  if (status) status.dataset.revert = revertView.state ?? 'none';
  if (verdictNode) verdictNode.textContent = displayOutcome === 'ready' ? 'Ready'
    : displayOutcome === 'running' ? 'Running'
      : displayOutcome === 'unknown' ? 'Run unavailable'
      : displayOutcome === 'passed' ? 'Passed'
      : displayOutcome === 'aborted' ? stabilityAbortVerdict(run)
      : displayOutcome === 'failed' ? 'Failed'
            : displayOutcome === 'cancelled' ? 'Cancelled by user'
              : displayOutcome === 'no-workload' ? 'No workload detected'
                : displayOutcome === 'warning' ? 'Warning' : 'Unavailable';
  if (detailNode) {
    const detail = displayOutcome === 'ready' ? 'WHEA: not started'
      : displayOutcome === 'running' ? 'WHEA: monitoring'
        : displayOutcome === 'unknown' ? 'The host no longer tracks this run.'
        : displayOutcome === 'failed' ? `WHEA reported ${wheaCount} new error${wheaCount === 1 ? '' : 's'} during the run`
          : displayOutcome === 'aborted' || displayOutcome === 'cancelled' ? ''
            : displayOutcome === 'passed' ? stabilityPassedWheaDetail(whea, run?.wheaWarning)
              : displayOutcome === 'warning' ? run?.reason ?? 'Stability checks found an issue.'
                : run?.reason ?? (displayOutcome === 'no-workload' ? 'No GPU workload was detected' : 'Stability test unavailable');
    const thresholdDetail = stabilityThresholdText(run?.thresholds);
    const fallbackDetail = stabilityThresholdFallbackText(run?.thresholdFallbacks, run?.thresholdLimits);
    detailNode.textContent = [detail, thresholdDetail, fallbackDetail].filter(Boolean).join(' · ');
    detailNode.hidden = !detail && !thresholdDetail && !fallbackDetail;
  }
  if (statusSeparator) statusSeparator.hidden = displayOutcome === 'aborted' || displayOutcome === 'cancelled';
  if (timeNode) {
    timeNode.hidden = !run;
    timeNode.textContent = active ? `${stressDurationText(elapsed)} of ${stressDurationText(duration)}` : stressDurationText(elapsed);
  }
  if (close) close.hidden = Boolean(active);
  if (durationField) durationField.hidden = Boolean(run);
  if (durationSelect) {
    const option = Array.from(durationSelect.options).find((item) => Number(item.dataset.value) === duration);
    durationSelect.value = option?.dataset.value ?? '30';
  }
  if (action) {
    action.disabled = false;
    action.className = `btn ${!run ? 'btn-primary' : active ? 'btn-danger' : ''}`.trim();
    action.textContent = !run ? 'Start stability test' : active ? 'Stop' : 'Close results';
  }
  if (footText) {
    footText.hidden = !run;
    footText.textContent = active ? `${stressDurationText(remaining)} remaining`
      : displayOutcome === 'aborted' || displayOutcome === 'cancelled'
        ? `Stopped at ${stressDurationText(elapsed)} of ${stressDurationText(duration)}`
        : `Completed in ${stressDurationText(elapsed)}`;
  }
  if (tdrPolicyNode) {
    // The host owns the verdict; this panel only surfaces it. A pending reboot
    // still warns even when the effective (boot-time) policy is safe.
    const warn = tdrPolicy !== null && (tdrPolicy.state !== 'safe' || tdrPolicy.rebootPending);
    const text = !warn ? ''
      : tdrPolicy.rebootPending ? TDR_RESTART_NOTE
        : tdrPolicy.state === 'unknown'
          ? (tdrPolicy.detail || 'Could not assess the TDR policy. Long-run tuning stays blocked.')
          : (tdrPolicy.detail || 'TDR policy is unsafe. Windows may reset the GPU driver during a long run.');
    tdrPolicyNode.hidden = text.length === 0;
    tdrPolicyNode.textContent = text;
  }
  if (note) {
    const telemetryNote = `Telemetry unavailable - utilization not sampled${run?.telemetryReason ? ` (${run.telemetryReason})` : ''}`;
    const noteText = !run ? 'Samples are captured only while a test is running.'
      : telemetryUnavailable ? telemetryNote
      : displayOutcome === 'passed' ? `Final sample after ${stressDurationText(elapsed)} of sustained load.`
        : displayOutcome === 'aborted' ? 'Load was released. The fan returned to automatic control.'
        : '';
    note.hidden = !noteText || (Boolean(active) && !telemetryUnavailable);
    note.textContent = noteText;
    note.classList.toggle('is-unavailable', telemetryUnavailable);
  }

  const values: Record<string, string> = {
    gpuClockMhz: stressMetricText(rawValues.gpuClockMhz),
    vramClockMhz: stressMetricText(rawValues.vramClockMhz),
    powerW: stressMetricText(rawValues.powerW),
    fanRpm: stressMetricText(rawValues.fanRpm),
    vramTempC: stressMetricText(rawValues.vramTempC),
    currentTempC: stressMetricText(rawValues.currentTempC),
    gpuUtilPct: stressMetricText(rawValues.gpuUtilPct),
    vramUsedBytes: hasVramAllocation
      ? `${stressVramAllocationText(allocationAchieved, partialAllocation)} / ${stressVramTargetText(allocationTarget)}`
      : stressVramText(rawValues.vramUsedBytes),
  };
  Object.entries(values).forEach(([key, value]) => {
    const node = dialog.querySelector<HTMLElement>(`[data-stability-stress-value="${key}"]`);
    const number = node?.querySelector<HTMLElement>('.sd-num');
    const cap = node?.querySelector<HTMLElement>('[data-stability-stress-cap]');
    const sampled = key === 'vramUsedBytes' && hasVramAllocation
      || Number.isFinite(rawValues[key]);
    if (number) number.textContent = value;
    node?.classList.toggle('is-empty', !sampled);
    node?.classList.toggle('is-allocation', key === 'vramUsedBytes' && hasVramAllocation);
    node?.classList.toggle('is-alert', displayOutcome === 'aborted' && breachedKey === key);
    if (cap) {
      const capacity = Number(limits.vramUsedBytes);
      const showPartial = key === 'vramUsedBytes' && hasVramAllocation && partialAllocation;
      cap.hidden = showPartial
        ? false
        : hasVramAllocation || !Number.isFinite(capacity) || capacity <= 0;
      cap.classList.toggle('is-partial', showPartial);
      cap.textContent = showPartial ? '(partial)'
        : cap.hidden ? '' : `of ${Math.round(capacity / 1e9).toLocaleString('en-US')}`;
    }
    const stat = dialog.querySelector<HTMLElement>(`[data-stability-stress-stat="${key}"]`);
    if (!stat || stat.dataset.stabilityStressMeter !== 'true') return;
    let meter = stat.querySelector<HTMLElement>('.sd-meter');
    if (!sampled) {
      meter?.remove();
      return;
    }
    if (!meter) {
      meter = el('div', { class: 'sd-meter', role: 'presentation' }, [el('span')]);
      stat.append(meter);
    }
    const fill = meter.querySelector<HTMLElement>('span');
    const meterValue = key === 'vramUsedBytes' && hasVramAllocation ? allocationAchieved : rawValues[key];
    const meterLimit = key === 'vramUsedBytes' && hasVramAllocation ? Number(allocationTarget) : limits[key];
    if (fill) fill.style.width = `${stressMetricFill(key, meterValue, { ...limits, [key]: meterLimit })}%`;
  });
}

function updateStabilityLabPanel(root: HTMLElement, state: AppState): void {
  const run = state.stabilityRun;
  const report = state.stabilityReports.at(-1) ?? null;
  const status = root.querySelector<HTMLElement>('[data-stability-status]');
  const counters = root.querySelector<HTMLElement>('[data-stability-counters]');
  const note = root.querySelector<HTMLElement>('[data-stability-note]');
  const start = root.querySelector<HTMLButtonElement>('[data-stability-start]');
  const cancel = root.querySelector<HTMLButtonElement>('[data-stability-cancel]');
  const active = run?.state === 'running';
  const sampleCount = run?.sampleCount ?? report?.sampleCount ?? 0;
  const thresholdBreaches = run?.thresholdBreaches ?? report?.thresholdBreaches ?? 0;
  // The badge is a pure function of the run the store holds: a run id the host
  // no longer tracks (state 'unknown') must never read as this report's
  // verdict, and a finished run keeps its terminal status instead of "Ready".
  const view = stabilityLabStatusView(run, report?.outcome, sampleCount, thresholdBreaches);
  // Autonomous (segmented) runs are summarized fail-closed from their segment
  // evidence: inconclusive/absent evidence can never read as passed here.
  const segmentOutcome = (report?.segmentEvidence !== undefined || run?.loadProfile === 'autonomous' || typeof run?.mode === 'string')
    ? stabilitySegmentOutcome(report?.segmentEvidence, report?.outcome ?? run?.outcome ?? null, {
      loadProfile: run?.loadProfile ?? null, mode: run?.mode ?? null, sampleCount, thresholdBreaches,
    })
    : null;
  const showSegmentSummary = segmentOutcome?.segmented === true && report !== null
    && run?.state !== 'running' && run?.state !== 'unknown';
  if (status) {
    // Reported revert failures show even on a cancelled terminal, and the same
    // evidence drives the text and the error styling (data-revert-severity).
    const badge = stabilityLabBadgeView(view, run, report);
    status.textContent = badge.text;
    status.dataset.outcome = view.tone;
    status.dataset.revert = badge.state ?? 'none';
    status.dataset.revertSeverity = badge.severity;
    if (showSegmentSummary && segmentOutcome) {
      const revertSuffixText = badge.text.startsWith(view.text) ? badge.text.slice(view.text.length) : '';
      status.textContent = segmentOutcome.label + revertSuffixText;
      status.dataset.outcome = segmentOutcome.verdict;
    }
  }
  if (counters) counters.textContent = run ? (run.state === 'unknown' ? 'No live data for this run' : `${run.sampleCount} samples · ${run.freshSampleCount} fresh · ${run.workloadEvidence ? 'GPU workload active' : run.workloadStatus === 'unavailable' ? 'workload unavailable' : run.workloadStatus === 'monitor-only' ? 'monitoring only' : run.workloadStatus === 'running' ? 'workload started · waiting for GPU utilization' : 'starting GPU workload'}`) : report ? `${report.sampleCount} samples · ${report.workloadEvidence ? 'workload evidence' : 'no workload evidence'}` : 'No run yet';
  if (counters && run?.state === 'running' && (run.mode || run.segmentIndex !== undefined)) {
    const segmentParts = [
      run.mode ? 'mode ' + run.mode : '',
      typeof run.segmentIndex === 'number' ? 'segment ' + run.segmentIndex : '',
    ].filter(Boolean);
    if (segmentParts.length > 0) counters.textContent = counters.textContent + ' · ' + segmentParts.join(' · ');
  }
  if (note) {
    note.textContent = view.note ?? run?.reason
      ?? (run?.workloadStatus === 'unavailable' ? `GPU workload unavailable: ${run.workloadReason ?? 'the selected adapter could not be opened'}`
        : run?.workloadStatus === 'monitor-only' ? 'Monitoring the selected GPU without a built-in workload.'
          : run?.workloadStatus === 'running' ? (run.workloadEvidence ? `GPU workload active on ${run.target?.name ?? 'the selected GPU'}.` : `Workload started on ${run.target?.name ?? 'the selected GPU'}; waiting for utilization telemetry.`)
            : report?.reason ?? 'Runs stay tied to the selected physical GPU.');
    if (showSegmentSummary && segmentOutcome) {
      note.textContent = segmentOutcome.copy
        + ' Segments: ' + segmentOutcome.passCount + ' passed · '
        + segmentOutcome.failCount + ' failed · ' + segmentOutcome.inconclusiveCount + ' inconclusive.';
    }
  }
  // The one parameter line (duration · load · cadence): the run's REAL values
  // while one exists, otherwise the configuration about to be sent.
  const paramsLine = root.querySelector<HTMLElement>('[data-stability-params]');
  if (paramsLine) {
    const configuredLoad = root.querySelector<DropdownElement>('.stability-lab-load-profile')?.value;
    const configuredCadence = Number(root.querySelector<HTMLInputElement>('.stability-lab-cadence')?.value);
    const configuredDuration = Number(root.querySelector<HTMLInputElement>('.stability-lab-duration')?.value);
    paramsLine.textContent = run
      ? stabilityTestSummary({ durationSec: run.effectiveDurationSec, loadProfile: run.loadProfile ?? null, cadenceMs: run.effectiveCadenceMs })
      : stabilityTestSummary({
        durationSec: configuredDuration,
        loadProfile: (configuredLoad || null) as StabilityLoadProfile | null,
        cadenceMs: configuredCadence,
      });
  }
  if (start) start.disabled = active;
  if (cancel) cancel.disabled = !active;
  updateStabilityStressDialog(root, state);
}

function renderStabilityLabPanel(state: AppState, ctx: PageContext): HTMLElement {
  const selected = state.devices.find((device) => device.id === state.deviceId) ?? state.devices[0] ?? null;
  const select = buildDropdown('', state.devices.map((device) => ({
    value: device.deviceKey ?? deviceHardwareKey(device),
    label: shortGpuName(device),
  })), {
    className: 'stability-lab-device',
    ariaLabel: STABILITY_TEST_NAME + ' GPU',
  });
  if (selected) select.value = selected.deviceKey ?? deviceHardwareKey(selected);
  // Load profile: Autonomous (mixed load) is preselected for the test
  // distributable; Soak remains selectable for A/B (its payload carries no
  // loadProfile, byte-identical to older hosts);
  // 'curve-sweep' is VF-internal only and is deliberately not offered here.
  const loadProfile = buildDropdown('', [
    { value: 'soak', label: stabilityLoadLabel('soak') ?? 'Soak' },
    { value: 'autonomous', label: stabilityLoadLabel('autonomous') ?? 'Autonomous' },
  ], {
    className: 'stability-lab-load-profile',
    ariaLabel: STABILITY_TEST_NAME + ' load profile',
  });
  loadProfile.value = 'autonomous';
  const cadence = el('input', { class: 'stability-lab-cadence', type: 'number', min: '250', max: '2000', step: '50', value: String(STABILITY_CADENCE_DEFAULT_MS), 'aria-label': 'Sampling interval in milliseconds' }) as HTMLInputElement;
  const duration = el('input', { class: 'stability-lab-duration', type: 'number', min: '10', max: '900', step: '10', value: '30', 'aria-label': 'Run duration in seconds' }) as HTMLInputElement;
  const start = el('button', { class: 'btn btn-primary', type: 'button', text: 'Start stability test', dataset: { stabilityStart: 'true' } }) as HTMLButtonElement;
  const cancel = el('button', { class: 'btn btn-secondary', type: 'button', text: 'Cancel', dataset: { stabilityCancel: 'true' } }) as HTMLButtonElement;
  const stressDialog = renderStabilityStressDialog();
  const paramsLine = el('p', { class: 'card-note', dataset: { stabilityParams: 'true' } });
  let collapsed = readCardCollapsed('monitoringStability');
  const body = collapsibleSectionBody({
    id: 'monitoring-stability-collapse-body',
    className: 'stability-lab-body collapsible-card-body' + (collapsed ? ' is-hidden' : ''),
    hidden: collapsed,
    children: [
      el('div', { class: 'stability-lab-controls' }, [
        el('label', { text: 'GPU' }, [select]),
        el('label', { text: 'Interval (ms)' }, [cadence]),
        el('label', { text: 'Duration (s)' }, [duration]),
        el('label', { text: 'Load' }, [loadProfile]),
        el('div', { class: 'stability-lab-actions' }, [start, cancel]),
      ]),
      paramsLine,
      el('p', { class: 'card-note', dataset: { stabilityCounters: 'true' }, text: 'No run yet' }),
      el('p', { class: 'card-note', dataset: { stabilityNote: 'true' }, text: 'Runs stay tied to the selected physical GPU.' }),
    ],
  });
  const toggle = collapsibleSectionToggleButton({
    name: STABILITY_TEST_NAME,
    controlsId: 'monitoring-stability-collapse-body',
    collapsed,
    toggleClass: 'telemetry-section-toggle',
    headingCopyClass: 'telemetry-section-heading-copy',
    chevronClass: 'telemetry-section-chevron',
    title: { text: STABILITY_TEST_NAME, className: 'card-title' },
    trailing: { text: 'Runs a bounded workload on the selected GPU while sampling telemetry.', className: 'card-note' },
    onToggle: () => {
      collapsed = !collapsed;
      setCollapsibleSectionCollapsed(body, toggle, STABILITY_TEST_NAME, collapsed, {
        mode: 'animated',
        animate: true,
        hiddenAtRest: true,
        persist: () => writeCardCollapsed('monitoringStability', collapsed),
      });
    },
  });
  const root = el('section', { class: 'card stability-lab-panel collapsible-card', dataset: { stabilityLab: 'true' } }, [
    el('div', { class: 'telemetry-section-heading collapsible-section-heading collapsible-card-heading' }, [
      toggle,
      el('span', { class: 'telemetry-live-badge', dataset: { stabilityStatus: 'true' }, text: 'Ready' }),
    ]),
    body,
    stressDialog,
  ]);
  const startRun = async () => {
    stressDialog.dataset.requested = 'true';
    stressDialog.dataset.dismissed = 'false';
    start.disabled = true;
    const dialogStart = stressDialog.querySelector<HTMLButtonElement>('[data-stability-stress-action]');
    if (dialogStart) dialogStart.disabled = true;
    try {
      // A monitor-only run never claims validation and never reverts: the
      // user owns whatever tuning is applied. onAbort is explicit; validation
      // stays off.
      const nextRun = await api.stabilityRunStart({
        deviceKey: select.value,
        cadenceMs: Number(cadence.value),
        durationSec: Number(duration.value),
        onAbort: 'none',
        // Autonomous (the default) asks for the segmented profile; an
        // explicit Soak choice sends nothing, so its payload is unchanged.
        ...(loadProfile.value === 'autonomous' ? { loadProfile: 'autonomous' as const } : {}),
      });
      dismissedStabilityRunId = null;
      ctx.store.set({ stabilityRun: nextRun });
    }
    catch (error) { const node = root.querySelector<HTMLElement>('[data-stability-note]'); if (node) node.textContent = error instanceof Error ? error.message : String(error); }
    finally { updateStabilityLabPanel(root, ctx.store.get()); }
  };
  start.addEventListener('click', () => { void startRun(); });
  // Keep the parameter line live while the user edits the configuration.
  const refreshParamsLine = (): void => updateStabilityLabPanel(root, ctx.store.get());
  duration.addEventListener('input', refreshParamsLine);
  cadence.addEventListener('input', refreshParamsLine);
  loadProfile.addEventListener('change', refreshParamsLine);
  cancel.addEventListener('click', async () => {
    const runId = ctx.store.get().stabilityRun?.runId;
    if (!runId) return;
    cancel.disabled = true;
    try { await api.stabilityRunCancel(runId); }
    catch (error) { const node = root.querySelector<HTMLElement>('[data-stability-note]'); if (node) node.textContent = error instanceof Error ? error.message : String(error); }
  });
  stressDialog.querySelector<DropdownElement>('[data-stability-stress-duration]')?.addEventListener('change', (event) => {
    const target = event.currentTarget as DropdownElement;
    duration.value = target.value;
  });
  stressDialog.querySelector<HTMLButtonElement>('[data-stability-stress-action]')?.addEventListener('click', async () => {
    const current = ctx.store.get().stabilityRun;
    const runId = current?.runId;
    if (!runId) {
      const selectedDuration = stressDialog.querySelector<DropdownElement>('[data-stability-stress-duration]');
      if (selectedDuration) duration.value = selectedDuration.value;
      await startRun();
      return;
    }
    if (current?.state !== 'running') {
      dismissedStabilityRunId = runId;
      stressDialog.dataset.dismissed = 'true';
      stressDialog.dataset.requested = 'false';
      stressDialog.hidden = true;
      return;
    }
    try { await api.stabilityRunCancel(runId); }
    catch (error) {
      const node = stressDialog.querySelector<HTMLElement>('[data-stability-stress-detail]');
      if (node) node.textContent = error instanceof Error ? error.message : String(error);
    }
  });
  stressDialog.querySelector<HTMLButtonElement>('[data-stability-stress-close]')?.addEventListener('click', () => {
    const runId = ctx.store.get().stabilityRun?.runId;
    if (runId) dismissedStabilityRunId = runId;
    stressDialog.dataset.dismissed = 'true';
    stressDialog.dataset.requested = 'false';
    stressDialog.hidden = true;
  });
  // Verify the run this panel inherited once, by id. The host answers live,
  // terminal or explicit "unknown", so a run this window can no longer ask
  // about surfaces as "Run unavailable" instead of frozen progress. One
  // request per render (never a timer), and only for a run still marked live.
  const retained = state.stabilityRun;
  if (retained?.state === 'running') {
    // The store snapshot this read is issued against: every push replaces the
    // whole store object, so object identity IS the revision. A push for the
    // SAME running id is still newer evidence and must win.
    const issuedAgainst = ctx.store.get();
    void api.stabilityRunStatus(retained.runId)
      .then((status) => {
        if (!status) return;
        if (ctx.store.get() !== issuedAgainst) return;
        ctx.store.set({ stabilityRun: status });
      })
      .catch(() => { /* the panel keeps the pushed status on a transport failure */ });
  }
  updateStabilityLabPanel(root, state);
  return root;
}

function renderMonitoringView(container: HTMLElement, ctx: PageContext): void {
  const m = mon;
  if (!m) return;
  clearMonitoringGraphBindings();
  clear(container);
  const s = ctx.store.get();
  refreshMonitoringGraphCeilings(s);
  m.metricCanvases = new Map();
  m.rangeNodes = new Map();
  m.metricGraphs = new Map();
  m.metricBindings = [];

  const monitoringSummary = el('div', { class: 'monitoring-summary-strip' }, [
    el('div', { class: 'monitoring-summary-live' }, [el('span', { class: 'status-dot status-ok' }), el('strong', { text: 'Live telemetry' })]),
    el('span', { class: 'monitoring-summary-note', text: 'Live values with compact rolling history' }),
  ]);

  let metricsCollapsed = readCardCollapsed('monitoringMetrics');
  const panelNodes: HTMLElement[] = [
    telemetryPanel('cpu', 'CPU', 'System', cpuMetricNodes(s), true, 'mon-readout-cpu'),
    telemetryPanel('system-memory', 'System memory', 'System', systemMetricNodes(s), true, 'mon-readout-system-memory'),
  ];
  const gpuOrder = dashboardGpuOrder(s.devices, s.deviceId);
  const appendGpuPair = (device: DeviceInfo | null, index: number, badge: string): void => {
    const label = gpuSectionLabel(index, gpuOrder.count);
    const gpuPanel = telemetryPanel(`gpu-${device?.id ?? 'vendor'}`, label, badge, gpuMetricNodes(device, s), true, index === 0 ? 'mon-readout-gpu' : `mon-readout-gpu-${index + 1}`);
    const memoryPanel = telemetryPanel(`gpu-memory-${device?.id ?? 'vendor'}`, `${label} memory`, badge, gpuMemoryMetricNodes(device, s), true, index === 0 ? 'mon-readout-gpu-memory' : `mon-readout-gpu-memory-${index + 1}`);
    panelNodes.push(el('div', { class: 'telemetry-gpu-pair', dataset: { telemetryGpuPair: String(device?.id ?? 'vendor') } }, [gpuPanel, memoryPanel]));
  };
  gpuOrder.devices.forEach((device, index) => {
    appendGpuPair(device, index, shortGpuName(device));
  });
  if (gpuOrder.count === 0 && s.osGpu) {
    const badge = shortGpuNameFromName(s.osGpu.name);
    appendGpuPair(null, 0, badge);
  }
  const panels = collapsibleSectionBody({
    id: 'monitoring-metrics-collapse-body',
    className: 'telemetry-metrics collapsible-card-body' + (metricsCollapsed ? ' is-hidden' : ''),
    hidden: metricsCollapsed,
    children: panelNodes,
  });
  // Hidden sparkline canvases have no layout box; force a full redraw on the
  // frame after the body becomes visible (and on the first expand when the
  // card was loaded collapsed) so the graphs paint at their real size.
  const scheduleMetricsRedraw = (): void => {
    window.requestAnimationFrame(() => {
      if (metricsCollapsed || !mon || monView !== 'monitoring') return;
      redrawAll(true);
    });
  };
  const metricsToggle = collapsibleSectionToggleButton({
    name: 'Metrics',
    controlsId: 'monitoring-metrics-collapse-body',
    collapsed: metricsCollapsed,
    toggleClass: 'telemetry-section-toggle',
    headingCopyClass: 'telemetry-section-heading-copy',
    chevronClass: 'telemetry-section-chevron',
    title: { text: 'Metrics', className: 'card-title' },
    trailing: { text: 'Pick a section to expand its full live readout.', className: 'card-note' },
    onToggle: () => {
      metricsCollapsed = !metricsCollapsed;
      setCollapsibleSectionCollapsed(panels, metricsToggle, 'Metrics', metricsCollapsed, {
        mode: 'animated',
        animate: true,
        hiddenAtRest: true,
        persist: () => writeCardCollapsed('monitoringMetrics', metricsCollapsed),
      });
      if (!metricsCollapsed) scheduleMetricsRedraw();
    },
  });
  const readout = el('section', { class: 'card arc-surface-card telemetry-metrics-card collapsible-card' }, [
    el('div', { class: 'telemetry-section-heading collapsible-section-heading collapsible-card-heading' }, [
      metricsToggle,
      el('span', { class: 'telemetry-live-badge', text: `${gpuOrder.count} GPU${gpuOrder.count === 1 ? '' : 's'}` }),
    ]),
    panels,
  ]);

  // The strip stays in the left column's track but outside the metrics
  // column itself, so the Log to file rail starts at the Stability test row
  // instead of at the top of the strip (see .monitoring-workspace grid rows).
  const workspace = el('div', { class: 'monitoring-workspace' }, [
    monitoringSummary,
    el('main', { class: 'monitoring-metrics-column' }, [renderStabilityLabPanel(s, ctx), readout]),
    renderTrackingPanel(s),
  ]);
  container.append(workspace);
  const metricsColumn = workspace.querySelector<HTMLElement>('.monitoring-metrics-column');
  if (metricsColumn && typeof ResizeObserver !== 'undefined') {
    monitoringResizeObserver = new ResizeObserver(() => redrawAll(true));
    monitoringResizeObserver.observe(metricsColumn);
  }
  redrawAll(true);
}

function redrawAll(force = false): void {
  if (!mon || monView !== 'monitoring' || mon.metricCanvases.size === 0) return;
  if (force) mon.fullRedrawPending = true;
  if (!mon.fullRedrawPending && mon.dirtySeries.size === 0) return;
  if (graphRedrawFrame !== null) return;
  // A telemetry push is emitted once per adapter, so a multi-GPU machine can
  // deliver multiple store updates in one paint interval. Coalesce those
  // updates into one frame so graphs never render an intermediate snapshot.
  graphRedrawFrame = window.requestAnimationFrame(() => {
    graphRedrawFrame = null;
    if (!mon || monView !== 'monitoring') return;
    const drawAll = mon.fullRedrawPending;
    mon.fullRedrawPending = false;
    const dirty = drawAll ? new Set(mon.metricCanvases.keys()) : new Set(mon.dirtySeries);
    mon.dirtySeries.clear();
    if (dirty.size === 0) return;
    // One cached palette read per theme (not per frame): every dirty series
    // below reuses the same resolved colors.
    const palette = graphPalette();
    for (const id of dirty) {
      const canvas = mon.metricCanvases.get(id);
      if (!canvas) continue;
      const range = drawMiniSeries(canvas, mon.series[id] ?? [], id, monitoringSeriesColor(id, palette), mon.graphCeilings.get(id));
      const nodes = mon.rangeNodes.get(id);
      if (nodes) {
        const unit = nodes.unit.textContent ?? '';
        nodes.line.textContent = range
          ? `${graphRangeValue(id, range.min)} - ${graphRangeValue(id, range.max)}${unit ? ` ${unit}` : ''}`
          : '-';
      }
      updateMetricGraphOverlay(id, range);
    }
  });
}

/**
 * 1.0.1 (N9): redraw the canvases NOW - a theme switch recolors the graphs
 * immediately (drawMiniSeries reads the CSS vars at draw time; without this
 * hook the graphs would keep the old palette until the next telemetry
 * tick). No-op when the Monitoring page is not mounted.
 */
export function redrawMonitoringGraphs(): void {
  redrawAll(true);
}
