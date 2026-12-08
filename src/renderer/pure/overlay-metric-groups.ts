// Unified overlay metric catalogue (pure, DOM-free).
//
// One grouped list serves the RTSS and Arc Power renderers. The groups are a
// presentation layer over the canonical stat ids; the persisted order and the
// renderers' fixed field order are never rewritten here.
//
// Availability is about the CURRENT GPU, not the selected renderer: a stat
// that the adapter cannot produce is annotated and disabled in the picker
// instead of being silently selectable.

export interface OverlayMetricGroup {
  id: string;
  label: string;
  note: string;
  stats: readonly string[];
}

export const OVERLAY_METRIC_GROUPS: readonly OverlayMetricGroup[] = [
  {
    id: 'cpu',
    label: 'CPU',
    note: 'Processor load, clocks, temperature, and power.',
    stats: ['cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power'],
  },
  {
    id: 'ram',
    label: 'RAM',
    note: 'System memory in use.',
    stats: ['memory-util'],
  },
  {
    id: 'gpu',
    label: 'GPU',
    note: 'Graphics engine, clocks, temperature, power, and fan.',
    stats: ['gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temp', 'gpu-power', 'gpu-fan'],
  },
  {
    id: 'vram',
    label: 'VRAM',
    note: 'Video-memory clock, usage, and temperature.',
    stats: ['gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp'],
  },
  {
    id: 'fps',
    label: 'FPS + API',
    note: 'Frame rate, percentile, and graphics API.',
    stats: ['fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'api'],
  },
  {
    id: 'frametime',
    label: 'Frametime',
    note: 'The optional frametime graph row.',
    stats: ['frametime'],
  },
];

/** The group a stat belongs to, or null for an unknown id. */
export function overlayMetricGroupOf(stat: string): OverlayMetricGroup | null {
  return OVERLAY_METRIC_GROUPS.find((group) => group.stats.includes(stat)) ?? null;
}

export interface OverlayGpuAvailability {
  integrated?: boolean;
  mobile?: boolean;
}

export interface OverlayMetricAvailability {
  available: boolean;
  /** Why the current adapter cannot produce the stat, or null. */
  reason: string | null;
}

/**
 * Integrated and mobile adapters expose shared system memory: they have no
 * board fan, no dedicated memory clock, and no VRAM temperature sensor. This
 * mirrors the Monitoring tiles (which omit those metrics for the same
 * adapters) and is evaluated from the adapter inventory, never from the
 * selected renderer.
 */
export function overlayMetricAvailability(stat: string, gpu: OverlayGpuAvailability | null): OverlayMetricAvailability {
  const sharedMemory = gpu?.integrated === true || gpu?.mobile === true;
  if (!sharedMemory) return { available: true, reason: null };
  switch (stat) {
    case 'gpu-fan':
      return { available: false, reason: 'Integrated GPUs have no board fan.' };
    case 'gpu-mem-clock':
      return { available: false, reason: 'Integrated GPUs have no dedicated memory clock.' };
    case 'gpu-vram-temp':
      return { available: false, reason: 'Integrated GPUs have no VRAM temperature sensor.' };
    default:
      return { available: true, reason: null };
  }
}

/** Every stat id in catalogue order (the flat picker/search order). */
export const OVERLAY_METRIC_STATS: readonly string[] = OVERLAY_METRIC_GROUPS.flatMap((group) => group.stats);
