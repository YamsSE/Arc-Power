// Shared telemetry history and palette values used by the Dashboard
// Performance pulse and the Monitoring graphs. Keeping these values in one
// DOM-free module prevents the two surfaces from silently drifting apart.

/** The Performance pulse keeps the most recent sixty telemetry samples. */
export const TELEMETRY_HISTORY_POINTS = 60;

/** The stock telemetry cadence used to translate samples to seconds. */
export const TELEMETRY_POLL_MS_DEFAULT = 600;

/**
 * The pulse's visible time span at the stock cadence. There are 59 intervals
 * between 60 samples; the renderer rounds this to 35 seconds for the label.
 */
export const TELEMETRY_HISTORY_WINDOW_S = ((TELEMETRY_HISTORY_POINTS - 1) * TELEMETRY_POLL_MS_DEFAULT) / 1000;
export const TELEMETRY_HISTORY_WINDOW_LABEL = `${Math.round(TELEMETRY_HISTORY_WINDOW_S)}-second`;

/**
 * Dashboard Performance pulse colors. The Monitoring canvases no longer use
 * these fixed hex values - they resolve theme tokens (see the graph palette
 * below) so a light theme never paints a 1.8:1 line on white.
 */
export const TELEMETRY_PULSE_COLORS = {
  utilization: '#43c7ff',
  temperature: '#f2b15b',
  power: '#b995ff',
  memory: '#55d6a5',
} as const;

/** Semantic role of one Monitoring graph series. */
export type TelemetrySeriesRole = 'utilization' | 'temperature' | 'power' | 'memory' | 'accent';

/**
 * Metric segment (see monitoringGraphSegment) -> semantic role. Unknown
 * segments fall back to the theme accent, matching the previous behavior for
 * metrics without a pulse counterpart.
 */
const TELEMETRY_SERIES_ROLES: Readonly<Record<string, TelemetrySeriesRole>> = {
  util: 'utilization',
  'cpu-util': 'utilization',
  temp: 'temperature',
  'vram-temp': 'temperature',
  'cpu-temp': 'temperature',
  power: 'power',
  'cpu-power': 'power',
  voltage: 'power',
  vram: 'memory',
  'ram-used': 'memory',
  'ram-capacity': 'memory',
  fan: 'memory',
};

export function telemetrySeriesRole(segment: string): TelemetrySeriesRole {
  return TELEMETRY_SERIES_ROLES[segment] ?? 'accent';
}

/**
 * Theme custom property carrying the color for each series role. They are
 * declared once in :root as var() references to the existing palette
 * (--accent, --warn, --brand-highlight, --success), so every [data-theme]
 * block resolves them through its own tokens without a per-theme override.
 */
export const TELEMETRY_SERIES_TOKENS: Readonly<Record<TelemetrySeriesRole, string>> = {
  utilization: '--graph-series-util',
  temperature: '--graph-series-temp',
  power: '--graph-series-power',
  memory: '--graph-series-memory',
  accent: '--accent',
};

/** Resolved theme colors for the Monitoring graph surfaces. */
export interface GraphPalette {
  axisText: string;
  tooltipText: string;
  series: Record<TelemetrySeriesRole, string>;
}

/** Reads one CSS custom property, typically getComputedStyle(...). */
export type CssTokenReader = (name: string) => string;

/**
 * Resolve the graph palette from CSS tokens. Kept pure (the caller supplies
 * the reader) so the token fallbacks are unit-testable with a fake
 * getComputedStyle. The axis/tooltip text colors are also applied by CSS;
 * carrying them here keeps one token contract shared by CSS, Canvas and tests.
 */
export function readGraphPalette(read: CssTokenReader): GraphPalette {
  const pick = (name: string, fallback: string): string => read(name).trim() || fallback;
  const accent = pick('--accent', '#8ea2ff');
  return {
    axisText: pick('--graph-axis-text', pick('--text-muted', '#adb7df')),
    tooltipText: pick('--graph-tooltip-text', pick('--text', '#eff1ff')),
    series: {
      utilization: pick(TELEMETRY_SERIES_TOKENS.utilization, accent),
      temperature: pick(TELEMETRY_SERIES_TOKENS.temperature, '#fbbf24'),
      power: pick(TELEMETRY_SERIES_TOKENS.power, '#b9c4ff'),
      memory: pick(TELEMETRY_SERIES_TOKENS.memory, '#34d399'),
      accent,
    },
  };
}

export interface GraphPaletteCache {
  /** Palette for `themeKey`, re-reading the tokens only when the key changes. */
  get(themeKey: string, read: CssTokenReader): GraphPalette;
  clear(): void;
}

/**
 * Cache the resolved palette per theme. getComputedStyle forces style
 * resolution, so the Monitoring redraw loop must not call it every animation
 * frame: the first frame after a theme change pays for one read, and every
 * later frame reuses the cached object. Keyed by the `data-theme` attribute.
 */
export function createGraphPaletteCache(): GraphPaletteCache {
  let cachedKey: string | null = null;
  let cachedPalette: GraphPalette | null = null;
  return {
    get(themeKey, read) {
      if (cachedPalette === null || cachedKey !== themeKey) {
        cachedPalette = readGraphPalette(read);
        cachedKey = themeKey;
      }
      return cachedPalette;
    },
    clear() {
      cachedKey = null;
      cachedPalette = null;
    },
  };
}
