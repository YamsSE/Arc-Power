// Arc Power Overlay panel model (pure, DOM-free).
//
// The live overlay window and the Overlay Editor preview both build their
// panel from this model. Row labels, field order, formatting, chip labels and
// the API/RAM vanish rules live here once, so the preview cannot drift from
// what the HUD renders.

import {
  apiLabelOf,
  cpuClockEstimateMarker,
  formatOverlayTemperature,
  normalizeOverlayStats,
  type OverlayRowCategory,
  type OverlayTemperatureUnit,
} from './overlay.ts';
import { gpuMemoryLabel } from './gpu-memory.ts';
import { chipLabelGpu, humanGpuName } from './chip-label.ts';

export interface ArcPowerPanelSample {
  utilPct?: number | null;
  gpuUtilPct?: number | null;
  gpuClockMhz?: number | null;
  memClockMhz?: number | null;
  gpuMemUsedBytes?: number | null;
  gpuMemorySource?: 'dedicated' | 'shared' | null;
  tempC?: number | null;
  memTempC?: number | null;
  vramTempC?: number | null;
  gpuVoltageV?: number | null;
  powerW?: number | null;
  fanRpm?: number[] | null;
  cpuUtilPct?: number | null;
  cpuFreqMhz?: number | null;
  cpuFreqSource?: import('../types.ts').TelemetrySample['cpuFreqSource'];
  cpuTempC?: number | null;
  cpuPowerW?: number | null;
  memoryUsedBytes?: number | null;
}

export interface ArcPowerPanelFps {
  fps: number | null;
  avgFps: number | null;
  low1Pct: number | null;
  low01Pct: number | null;
  p99: number | null;
  frameTimeMs: number | null;
}

export interface ArcPowerPanelGpuEntry {
  sample: ArcPowerPanelSample | null;
  /** The adapter name (sample deviceName or inventory name). */
  name: string | null;
  ordinal: number;
}

export interface ArcPowerPanelInput {
  stats: unknown;
  fps: ArcPowerPanelFps;
  api: string | null;
  /** The merged CPU/system lane the live renderer formats. */
  cpuSample: ArcPowerPanelSample | null;
  cpuHumanName?: string | null;
  cpuChipLabel?: string | null;
  ramTotalBytes: number | null;
  gpuEntries: readonly ArcPowerPanelGpuEntry[];
  chipNames: boolean;
  temperatureUnit: OverlayTemperatureUnit;
  /** Optional user labels keyed by the HUD category they replace. */
  rowLabels?: Partial<Record<OverlayRowCategory, string>>;
}

export interface ArcPowerPanelRow {
  label: string;
  values: string[];
}

export interface ArcPowerPanelSummaryItem {
  id: string;
  label: string;
  value: string;
  enabled: boolean;
}

export interface ArcPowerPanelGpuSection {
  title: string;
  ordinal: number;
  rows: ArcPowerPanelRow[];
  vramRows: ArcPowerPanelRow[];
}

export interface ArcPowerPanelModel {
  summaryItems: ArcPowerPanelSummaryItem[];
  /** Custom heading above the FPS summary, or null for the stock (no) heading. */
  fpsTitle: string | null;
  summaryVisible: boolean;
  frametimeVisible: boolean;
  frametimeValue: string;
  frametimeLabel: string;
  cpuTitle: string;
  cpuRows: ArcPowerPanelRow[];
  ram: { visible: boolean; label: string; value: string };
  gpuSections: ArcPowerPanelGpuSection[];
  api: { visible: boolean; value: string; label: string };
}

export function capNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** The panel's compact value format: a glued unit, '-' for an absent read. */
export function capValue(value: unknown, suffix: string, decimals = 0): string {
  const n = capNumber(value);
  if (n === null) return '-';
  const text = decimals > 0 ? n.toFixed(decimals) : String(Math.round(n));
  return text + suffix;
}

export function capGb(value: unknown): number | null {
  const n = capNumber(value);
  return n === null ? null : n / 1e9;
}

export function capTemperature(valueC: unknown, unit: OverlayTemperatureUnit): string {
  return formatOverlayTemperature(capNumber(valueC), unit);
}

/** The GPU section title, including the chip-name cut-down rule. */
export function arcpowerGpuTitle(
  name: string | null,
  ordinal: number,
  chipNames: boolean,
  multiple = false,
): string {
  // The ordinal fallback is only for disambiguating several rendered
  // adapters; a single GPU heading stays "GPU" even when its physical
  // ordinal is 2.
  const fallback = multiple ? `GPU ${ordinal}` : 'GPU';
  if (chipNames) {
    return chipLabelGpu(name)
      ?? (humanGpuName(name) ?? (typeof name === 'string' && name.trim() ? name.trim() : fallback));
  }
  return humanGpuName(name)
    ?? (typeof name === 'string' && name.trim() ? name.trim() : fallback);
}

/** The CPU title, including the chip-name cut-down rule. */
export function arcpowerCpuTitle(
  human: string | null | undefined,
  chip: string | null | undefined,
  chipNames: boolean,
): string {
  if (!chipNames) return human ?? 'CPU';
  return chip ?? human ?? 'CPU';
}

/**
 * Build the live panel model. Field order matches the shipped HUD:
 * GPU Load -> GPU Temp -> GPU Power -> GPU Fan, then one VRAM row per
 * adapter; CPU Clock -> CPU Load -> CPU Package (+ standalone temp);
 * the FPS summary in Average / 1% Low / 0.1% Low / 99%tile / FPS order.
 */
export function arcpowerPanelModel(input: ArcPowerPanelInput): ArcPowerPanelModel {
  const enabled = new Set(normalizeOverlayStats(input.stats));
  const unit = input.temperatureUnit;
  const cpu = input.cpuSample;

  const summaryItems: ArcPowerPanelSummaryItem[] = [
    { id: 'fps-avg', label: 'AVG FPS', value: capValue(input.fps.avgFps, 'FPS'), enabled: enabled.has('fps-avg') },
    { id: 'fps-1pct-low', label: '1%', value: capValue(input.fps.low1Pct, 'FPS'), enabled: enabled.has('fps-1pct-low') },
    { id: 'fps-01pct-low', label: '0.1%', value: capValue(input.fps.low01Pct, 'FPS'), enabled: enabled.has('fps-01pct-low') },
    { id: 'fps-99pct', label: '99%', value: capValue(input.fps.p99, 'FPS'), enabled: enabled.has('fps-99pct') },
    { id: 'fps', label: 'FPS', value: capValue(input.fps.fps, 'FPS'), enabled: enabled.has('fps') },
  ];
  // The live panel keeps the FPS section when only the frametime card is on.
  const summaryVisible = summaryItems.some((item) => item.enabled);
  const fpsTitle = input.rowLabels?.fps ?? null;

  const cpuRows: ArcPowerPanelRow[] = [];
  if (enabled.has('cpu-clock')) cpuRows.push({ label: 'CPU clock', values: [cpuClockEstimateMarker(cpu?.cpuFreqMhz, cpu?.cpuFreqSource) + capValue(cpu?.cpuFreqMhz, 'MHz')] });
  if (enabled.has('cpu-util')) cpuRows.push({ label: 'CPU util', values: [capValue(cpu?.cpuUtilPct, '%')] });
  if (enabled.has('cpu-power')) {
    const values = [capValue(cpu?.cpuPowerW, 'W', 1)];
    if (enabled.has('cpu-temp')) values.push(capTemperature(cpu?.cpuTempC, unit));
    cpuRows.push({ label: 'CPU power', values });
  } else if (enabled.has('cpu-temp')) {
    cpuRows.push({ label: 'CPU temp', values: [capTemperature(cpu?.cpuTempC, unit)] });
  }

  const used = capGb(cpu?.memoryUsedBytes);
  const total = capGb(input.ramTotalBytes);
  const ram = {
    visible: enabled.has('memory-util'),
    label: input.rowLabels?.ram ?? 'RAM',
    value: used !== null && total !== null ? `${used.toFixed(1)}/${total.toFixed(1)}GB` : '-',
  };

  const multipleGpus = input.gpuEntries.length > 1;
  const gpuSections: ArcPowerPanelGpuSection[] = input.gpuEntries.map((entry) => {
    const sample = entry.sample;
    const rows: ArcPowerPanelRow[] = [];
    const load = [capValue(sample?.utilPct ?? sample?.gpuUtilPct, '%')];
    if (enabled.has('gpu-clock')) load.push(capValue(sample?.gpuClockMhz, 'MHz'));
    if (enabled.has('gpu-util') || enabled.has('gpu-clock')) rows.push({ label: 'GPU util', values: load });
    if (enabled.has('gpu-temp')) rows.push({ label: 'GPU temp', values: [capTemperature(sample?.tempC, unit)] });
    const power: string[] = [];
    if (enabled.has('gpu-voltage')) power.push(capValue(sample?.gpuVoltageV, 'V', 3));
    if (enabled.has('gpu-power')) power.push(capValue(sample?.powerW, 'W', 1));
    if (power.length > 0) rows.push({ label: 'GPU power', values: power });
    if (enabled.has('gpu-fan')) rows.push({ label: 'GPU fan', values: [capValue(sample?.fanRpm?.[0], 'RPM')] });

    const vramValues: string[] = [];
    if (enabled.has('gpu-mem-clock')) vramValues.push(capValue(sample?.memClockMhz, 'MHz'));
    if (enabled.has('gpu-vram')) vramValues.push(capValue(capGb(sample?.gpuMemUsedBytes), 'GB', 1));
    if (enabled.has('gpu-vram-temp')) vramValues.push(capTemperature(sample?.vramTempC ?? sample?.memTempC, unit));
    const numbered = multipleGpus ? ` ${entry.ordinal}` : '';
    const vramLabel = input.rowLabels?.vram ?? gpuMemoryLabel(sample?.gpuMemorySource);
    const vramRows: ArcPowerPanelRow[] = vramValues.length > 0
      ? [{ label: `${vramLabel}${numbered}`, values: vramValues }]
      : [];
    const gpuLabel = input.rowLabels?.gpu;
    return {
      title: gpuLabel
        ? `${gpuLabel}${multipleGpus ? ` ${entry.ordinal}` : ''}`
        : arcpowerGpuTitle(entry.name, entry.ordinal, input.chipNames, multipleGpus),
      ordinal: entry.ordinal,
      rows,
      vramRows,
    };
  });

  const apiLabel = apiLabelOf(input.api);
  const api = {
    visible: enabled.has('api') && apiLabel !== null,
    value: apiLabel ?? '',
    label: input.rowLabels?.api ?? 'API',
  };

  return {
    summaryItems,
    fpsTitle,
    summaryVisible,
    frametimeVisible: enabled.has('frametime'),
    frametimeValue: capValue(input.fps.frameTimeMs, 'ms', 1),
    frametimeLabel: input.rowLabels?.frametime ?? 'Frametime',
    cpuTitle: input.rowLabels?.cpu ?? arcpowerCpuTitle(input.cpuHumanName, input.cpuChipLabel, input.chipNames),
    cpuRows,
    ram,
    gpuSections,
    api,
  };
}

/** Whether a HUD category block has anything to render in this model. */
export function arcpowerPanelSectionVisible(category: string, model: ArcPowerPanelModel): boolean {
  switch (category) {
    case 'fps': return model.summaryVisible;
    case 'frametime': return model.frametimeVisible;
    case 'cpu': return model.cpuRows.length > 0;
    case 'ram': return model.ram.visible;
    case 'gpu': return model.gpuSections.some((section) => section.rows.length > 0);
    case 'vram': return model.gpuSections.some((section) => section.vramRows.length > 0);
    case 'api': return model.api.visible;
    default: return false;
  }
}
