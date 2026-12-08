// Overlay Editor preview helpers (pure, DOM-free).
//
// The RTSS branch calls the shared RTSS text formatter - the exact module the
// native publisher uses - in its plain-text path. The editor therefore shows
// the same flat, fixed-order lines RTSS receives, not a hand-built mock.

import { buildRtssTelemetryText } from '../../shared/rtss-osd-format.js';
import type { OverlayTemperatureUnit, OverlaySample } from './overlay.ts';
import type { OverlayPosition } from '../types.ts';

export interface OverlayPreviewVisuals {
  position: OverlayPosition;
  scale: number;
  color: string;
  labelColor: string;
  valueColor: string;
  temperatureUnit: OverlayTemperatureUnit;
  chipNames: boolean;
  monitoredDeviceKeys: string[] | null;
}

export interface OverlayRtssPreviewInput {
  sample: (OverlaySample & { deviceName?: string | null }) | null;
  /** Every monitored adapter, so the preview and publisher agree on multi-GPU rows. */
  gpus?: Array<Record<string, unknown>> | null;
  cpuName?: string | null;
  fps: {
    fps: number | null;
    avgFps: number | null;
    low1Pct: number | null;
    low01Pct: number | null;
    p99: number | null;
    frameTimeMs: number | null;
    api: string | null;
  };
  stats: readonly string[];
  /** The v2 row plan; drives the emitted RTSS line order. */
  rows: readonly unknown[];
  visuals: OverlayPreviewVisuals;
  deviceOrdinals?: Map<string, number> | null;
}

/**
 * The RTSS surface as plain lines. formatTagsSupported: false is a real
 * publisher path (older RTSS versions), and it contains the same labels,
 * values and fixed line order as the hypertext surface.
 */
export function overlayRtssPreviewLines(input: OverlayRtssPreviewInput): string[] {
  const telemetry = {
    ...((input.sample ?? {}) as Record<string, unknown>),
    ...(input.gpus && input.gpus.length > 0 ? { gpus: input.gpus } : {}),
  };
  const text = buildRtssTelemetryText({
    telemetry,
    cpuName: input.cpuName ?? null,
    fps: input.fps,
    settings: {
      stats: [...input.stats],
      position: input.visuals.position,
      scale: input.visuals.scale,
      color: input.visuals.color,
      labelColor: input.visuals.labelColor,
      valueColor: input.visuals.valueColor,
      temperatureUnit: input.visuals.temperatureUnit,
      overlayChipNames: input.visuals.chipNames,
      monitoredDeviceKeys: input.visuals.monitoredDeviceKeys,
      rows: input.rows as Array<{ stats?: string[] } | null>,
    },
    formatTagsSupported: false,
    deviceOrdinals: input.deviceOrdinals ?? null,
  });
  return text.length > 0 ? text.split('\n') : [];
}
