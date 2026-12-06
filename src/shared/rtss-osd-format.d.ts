// Type surface for the shared RTSS OSD formatter (renderer + publisher).
// The publisher is plain ESM; the Overlay Editor preview imports the same
// module through this declaration.

export const RTSS_OSD_MAX_TEXT: number;
export function finite(value: unknown): boolean;

export interface RtssTextOptions {
  lineBreaks?: boolean;
  backspace?: boolean;
}

export function safeRtssText(value: unknown, options?: RtssTextOptions): string;
export function shortGpuLabel(value: unknown, fallback?: string): string;
export function statsOf(settings: unknown): Set<string>;
export function statEnabled(stats: Set<string>, id: string): boolean;
export function gpuLike(value: unknown): boolean;
export function gpuEntries(telemetry: unknown): unknown[];
export function orderedRowCategories(rows: unknown): string[];

export interface RtssFpsPayload {
  fps?: number | null;
  frameTimeMs?: number | null;
  avgFps?: number | null;
  low1Pct?: number | null;
  low01Pct?: number | null;
  p99?: number | null;
  api?: string | null;
}

export interface RtssTextSettings {
  stats?: string[] | null;
  position?: string | null;
  scale?: number | null;
  color?: string | null;
  labelColor?: string | null;
  valueColor?: string | null;
  temperatureUnit?: 'C' | 'F' | null;
  overlayChipNames?: boolean | null;
  monitoredDeviceKeys?: string[] | null;
  /** v2 row plan; omitted means the canonical line order. */
  rows?: Array<{ stats?: string[] } | null> | null;
  formatTagsSupported?: boolean;
}

export interface RtssTelemetryTextInput {
  telemetry?: Record<string, unknown>;
  cpuName?: string | null;
  fps?: RtssFpsPayload;
  settings?: RtssTextSettings;
  graphObjectTagsSupported?: boolean;
  formatTagsSupported?: boolean;
  graphObjectOffset?: number;
  deviceOrdinals?: Map<string, number> | null;
}

export function buildRtssTelemetryText(input?: RtssTelemetryTextInput): string;
