// Arc Power - M5/M6 software-overlay model (pure, DOM-free; unit-tested).
//
// The overlay window renders SIX BOLD monospace lines (FPS / CPU / RAM /
// GPU / VRAM / API - the M13 API row joined above the frametime graph)
// plus a frametime polyline. This module owns the line
// formatting + the frametime derivation so the renderer stays thin; every
// function here is unit-tested (the cheap-oracle seam of the milestone).
// The example strings in the plan are ILLUSTRATIVE - the tests pin the
// REAL expected strings. M16 (amended 2026-08-11): the GPU VOLTAGE is a
// FIELD INSIDE the GPU row (between the temp and the power fields) - the
// standalone Voltage row is gone, the overlay is back to the SIX lines.
//
// Field format: one value + its GLUED unit per field ('42%', '4.3GHz',
// '61°C' - M18: the unit never carries a leading space, the value and the
// unit are one token), '-' for a null field (the unit is dropped with it -
// the honest degrade, never an invented number). Two spaces separate the
// fields (column alignment like the monitor log).
//
// M6: the lines are STATS-AWARE - overlayLines(sample, fps, stats) builds
// each line from the ENABLED stats only (a stat off -> its field vanishes;
// ALL of a line's stats off -> the line writes '' - the renderer KEEPS the
// fixed overlay.html divs and only empties them, never removes them, so the
// getElementById pins + the layout stay intact). The frametime stat is NOT
// a line - it feeds the separate deriveFrameTimeMs + the canvas visibility
// (frametimeEnabled). The percentage formatter ROUNDS to whole percents
// (42.12345678 -> '42%' - the M6 decimals fix; the real OS GPUEngine counter
// is a float and the raw digits used to show in the overlay readout).

import { ghzFreq, gbValue } from './sysinfo.ts';
import { gpuMemoryLabel, isUsableGpuMemoryBytes } from './gpu-memory.ts';
import { TELEMETRY_POLL_MS_DEFAULT } from './telemetry-visuals.ts';
import type { OverlayPosition } from '../types.ts';

/** The 4 overlay corners (the persisted-truth owner is profile-store.js;
 *  this is the renderer mirror - keep both in lockstep). */
export const OVERLAY_POSITIONS: readonly OverlayPosition[] = [
  'top-left', 'top-right', 'bottom-left', 'bottom-right',
];

/** The Settings-card position labels (one per corner). */
export const OVERLAY_POSITION_LABELS: Record<OverlayPosition, string> = {
  'top-left': 'Top left',
  'top-right': 'Top right',
  'bottom-left': 'Bottom left',
  'bottom-right': 'Bottom right',
};

/** M24: the overlay THEME ids - the persisted-truth owner is
 *  profile-store.js; this is the renderer mirror (keep both in lockstep).
 *  'classic' is the stock product theme. A persisted 'arc' is a retired
 *  compatibility value; the resolver ignores it and renders classic. Absent/
 *  garbage -> 'classic' (the store's default). */
export const OVERLAY_THEMES: readonly string[] = ['classic', 'arc'];
/** M24: the product-default overlay theme ('arc' - the redesign; the
 *  persisted-truth owner is profile-store.js, keep both in lockstep). */
export const OVERLAY_THEME_DEFAULT = 'classic';
export type OverlayTemperatureUnit = 'C' | 'F';
export const OVERLAY_TEMPERATURE_UNIT_DEFAULT: OverlayTemperatureUnit = 'C';

export function isValidOverlayTemperatureUnit(value: unknown): value is OverlayTemperatureUnit {
  return value === 'C' || value === 'F';
}

export interface OverlayTemperatureUnitToggle {
  checked: boolean;
  disabled: boolean;
}

/** Persist a shared temperature unit and resync the current settings control.
 * The control is looked up again after saving because other settings can
 * rebuild the page while this request is pending. */
export function createOverlayTemperatureUnitChangeHandler(options: {
  getCurrentUnit: () => OverlayTemperatureUnit;
  setCurrentUnit: (unit: OverlayTemperatureUnit) => void;
  save: (unit: OverlayTemperatureUnit) => Promise<unknown>;
  getToggle: () => OverlayTemperatureUnitToggle | null;
  setSaving: (saving: boolean) => void;
  onSaved: (unit: OverlayTemperatureUnit) => void;
  onError: (error: unknown) => void;
}): (unit: OverlayTemperatureUnit) => Promise<void> {
  let saving = false;
  return async (unit) => {
    let toggle = options.getToggle();
    if (!isValidOverlayTemperatureUnit(unit)) return;
    if (saving) {
      if (toggle) toggle.checked = options.getCurrentUnit() === 'F';
      return;
    }
    if (unit === options.getCurrentUnit()) return;
    const previous = options.getCurrentUnit();
    saving = true;
    options.setSaving(true);
    if (toggle) toggle.disabled = true;
    try {
      try {
        await options.save(unit);
      } catch (error) {
        options.setCurrentUnit(previous);
        options.onError(error);
        return;
      }
      options.setCurrentUnit(unit);
      options.onSaved(unit);
    } finally {
      saving = false;
      options.setSaving(false);
      // Query after the await: render() can replace this input during save.
      toggle = options.getToggle();
      if (toggle) {
        toggle.checked = options.getCurrentUnit() === 'F';
        toggle.disabled = false;
      }
    }
  };
}

export function formatOverlayTemperature(valueC: number | null, preferredUnit: unknown = OVERLAY_TEMPERATURE_UNIT_DEFAULT): string {
  if (valueC === null || !Number.isFinite(valueC)) return '-';
  const unit = isValidOverlayTemperatureUnit(preferredUnit) ? preferredUnit : OVERLAY_TEMPERATURE_UNIT_DEFAULT;
  const value = unit === 'F' ? valueC * 9 / 5 + 32 : valueC;
  return `${Math.round(value)}°${unit}`;
}

/** Optional overlay presentation providers. RTSS remains the default; the
 * Arc Power Overlay is Arc Power's independent hook-free renderer. The legacy
 * persisted spelling `capframex` is read as `arcpower`. */
export const OVERLAY_RENDERERS = ['rtss', 'arcpower'] as const;
export type OverlayRenderer = typeof OVERLAY_RENDERERS[number];

/** Canonical overlay provider id, or null for an unknown value. */
export function normalizeOverlayRenderer(v: unknown): OverlayRenderer | null {
  if (v === 'capframex') return 'arcpower';
  return typeof v === 'string' && (OVERLAY_RENDERERS as readonly string[]).includes(v)
    ? v as OverlayRenderer
    : null;
}

export function isValidOverlayRenderer(v: unknown): v is OverlayRenderer {
  return typeof v === 'string' && (OVERLAY_RENDERERS as readonly string[]).includes(v);
}

/** M24: whether v is one of the two overlay theme ids. */
export function isValidOverlayTheme(v: unknown): v is 'classic' | 'arc' {
  return typeof v === 'string' && (OVERLAY_THEMES as readonly string[]).includes(v);
}

/** M23: the ADVANCED overlay's anchored-edge ids (the persisted-truth owner
 *  is profile-store.js - the HUD's lockstep family; this mirror joins the
 *  same module. Keep both in lockstep). The panel anchors to the PRIMARY
 *  display's left or right edge (Adrenaline opens on the right). */
export const ADVANCED_OVERLAY_POSITIONS: readonly string[] = ['left', 'right'];

/** The advanced-overlay position select labels. */
export const ADVANCED_OVERLAY_POSITION_LABELS: Record<string, string> = {
  left: 'Left edge',
  right: 'Right edge',
};

/** M23: whether v is one of the advanced-overlay anchored-edge ids. */
export function isValidAdvancedOverlayPosition(v: unknown): v is 'left' | 'right' {
  return typeof v === 'string' && (ADVANCED_OVERLAY_POSITIONS as readonly string[]).includes(v);
}

/** The RTSS scale slider's range (mirrored in ipc-core's clamp). The
 * persisted app-scale uses quarter-size steps from 0.5x through 2x. */
export const OVERLAY_SCALE_MIN = 0.5;
export const OVERLAY_SCALE_MAX = 2.0;
export const OVERLAY_SCALE_STEP = 0.25;

/** M17e: the overlay polling-rate slider's range + default. */
export const OVERLAY_POLL_MS_MIN = 100;
export const OVERLAY_POLL_MS_MAX = 2000;
export const OVERLAY_POLL_MS_DEFAULT = TELEMETRY_POLL_MS_DEFAULT;

/**
 * M6/M7a: the canonical overlay stat ids (the persisted-truth owner is
 * profile-store.js; this is the renderer mirror - keep both in lockstep
 * like the positions). A stat off -> its field/line vanishes; the
 * frametime id is NOT a line - it drives the canvas strip visibility.
 * M7a: 'fps-1pct-low' + 'fps-99pct' ride the FPS row (right after the M12
 * AVG / 0.1% pair) - the 1% / 99% percentile stats.
 * M10a: 'api' (the foreground-window Graphics-API badge) rides AFTER
 * 'fps-99pct' - the tickbox renders after '99%' while the ROW renders
 * the badge in its OWN standalone line (M13: the api field LEFT the FPS
 * row - the apiLine row sits between the VRAM row and the frametime
 * strip; the row order and the tickbox order are independent - the
 * apiLine content is explicit in overlayLines). The API value is not
 * prefixed with a row header.
 * M12: 'fps-avg' + 'fps-01pct-low' (the window-AVG / 0.1% row stats)
 * ride right after 'fps' (the row field order); 'memory-util' (the Memory
 * row) joins after the CPU stats; 'gpu-vram' stays where it was - it now
 * feeds the standalone VRAM row.
 * M13: 'cpu-power' (the CPU wattage field) joins right after 'cpu-temp'
 * (the row field order - the watt renders after the temp on the CPU row).
 * M16: 'gpu-voltage' (the GPU-row voltage field - the amended shape has NO
 * standalone Voltage row: the field renders INSIDE the GPU row between the
 * temp and the power fields) joins after 'gpu-clock'; 'gpu-vram-temp' (the
 * VRAM row's trailing field) closes the GPU stats.
 */
// M25: reordered by category for compactness: CPU / RAM / GPU / VRAM / FPS / API.
export const OVERLAY_STAT_IDS: readonly string[] = [
  'cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power',
  'memory-util',
  'gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temp', 'gpu-power', 'gpu-fan',
  'gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp',
  'fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct',
  'api', 'frametime',
];

/** M17g (the user's stock overlay settings): the DEFAULT overlayStats set -
 *  the user's 11 ON (fps, api, cpu-util, cpu-temp, cpu-power, memory-util,
 *  gpu-util, gpu-temp, gpu-power, gpu-vram, frametime) / the OTHERS OFF.
 *  The renderer mirror of the store's OVERLAY_STATS_DEFAULT (the
 *  persisted-truth owner is profile-store.js - keep both in lockstep);
 *  absent/garbage overlayStats degrades to this set (the M6 full-set
 *  default FLIPS). */
// M25: reordered by category (CPU / RAM / GPU / VRAM / FPS / API).
export const OVERLAY_STATS_DEFAULT: readonly string[] = [
  'cpu-util', 'cpu-temp', 'cpu-power',
  'memory-util',
  'gpu-util', 'gpu-temp', 'gpu-power', 'gpu-vram',
  'fps', 'api', 'frametime',
];

// Metric-label convention: sentence case with acronyms preserved (CPU, GPU,
// RAM, VRAM, API, FPS). The chip drops the repeated category prefix; the
// picker keeps it. Every new stat follows this rule.
/** M6: the full metric-picker labels (one per stat id). */
export const OVERLAY_STAT_LABELS: Record<string, string> = {
  fps: 'FPS',
  'fps-avg': 'AVG FPS',
  'fps-01pct-low': '0.1%',
  'fps-1pct-low': '1%',
  'fps-99pct': '99%',
  api: 'Graphics API',
  'cpu-util': 'CPU util',
  'cpu-clock': 'CPU clock',
  'cpu-temp': 'CPU temp',
  // M13: the CPU wattage stat (the CPU-row watt field after the temp).
  'cpu-power': 'CPU power',
  // M13: the Memory row's label renames to RAM (the stat id stays
  // 'memory-util' - internal, zero churn).
  'memory-util': 'RAM',
  'gpu-util': 'GPU util',
  'gpu-clock': 'GPU core clock',
  // M16: the GPU voltage stat - a FIELD INSIDE the GPU row (between the
  // temp and the power fields - the amended shape; the standalone Voltage
  // row is gone). This is the tickbox label.
  'gpu-voltage': 'GPU voltage',
  'gpu-temp': 'GPU temp',
  'gpu-power': 'GPU power',
  'gpu-fan': 'GPU fan',
  // M16: the mem-clock stat LEFT the GPU row - it now leads the VRAM row
  // ('MemClock;VRAM;VramTEMP' - the user's requested order).
  'gpu-mem-clock': 'Mem clock',
  'gpu-vram': 'VRAM',
  'gpu-vram-temp': 'VRAM temp',
  frametime: 'Frametime',
};

/** Compact chip labels for the Overlay Editor section rows. The section
 *  label already names the category, so the chip drops the repeated prefix
 *  ("GPU core clock" -> "Core clock"). Full labels stay in the picker menu.
 *  Convention: sentence case with acronyms preserved (CPU, GPU, RAM, VRAM,
 *  API, FPS); see OVERLAY_STAT_LABELS. */
export const OVERLAY_STAT_CHIP_LABELS: Record<string, string> = {
  'cpu-util': 'Util',
  'cpu-clock': 'Clock',
  'cpu-temp': 'Temp',
  'cpu-power': 'Power',
  'memory-util': 'RAM',
  'gpu-util': 'Util',
  'gpu-clock': 'Core clock',
  'gpu-voltage': 'Voltage',
  'gpu-temp': 'Temp',
  'gpu-power': 'Power',
  'gpu-fan': 'Fan',
  'gpu-mem-clock': 'Mem clock',
  'gpu-vram': 'VRAM',
  'gpu-vram-temp': 'VRAM temp',
  'fps': 'FPS',
  'fps-avg': 'AVG FPS',
  'fps-01pct-low': '0.1%',
  'fps-1pct-low': '1%',
  'fps-99pct': '99%',
  api: 'Graphics API',
  frametime: 'Frametime',
};

export function overlayStatChipLabel(stat: string): string {
  return OVERLAY_STAT_CHIP_LABELS[stat] ?? OVERLAY_STAT_LABELS[stat] ?? stat;
}

/** M6: the overlay text color presets (white = the stock color; the custom
 *  hex input accepts any /^#[0-9a-fA-F]{6}$/ value). */
export const OVERLAY_COLOR_PRESETS: readonly string[] = [
  '#ffffff', '#ffe600', '#00ff88', '#00d5ff', '#ff9500', '#ff3b30', '#ff2dd4',
];

/**
 * M7b (fix 4): the overlay BACKGROUND box defaults (the Appearance card's
 * Background section - the persisted-truth owner is profile-store.js; the
 * main-side mirror is overlay.js). The box is black at 0.5 opacity - a
 * translucent box behind the HUD, hidden until overlayBgEnabled.
 */
export const OVERLAY_BG_COLOR_DEFAULT = '#000000';
export const OVERLAY_BG_OPACITY_DEFAULT = 0.5;

/** M7b: clamp the background opacity to 0..1 (garbage degrades to the 0.5
 *  default - the renderer mirror of the store's clamp). */
export function clampOverlayBgOpacity(v: unknown): number {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : OVERLAY_BG_OPACITY_DEFAULT;
  return Math.min(1, Math.max(0, n));
}

/** M17e: clamp the overlay polling-rate to the slider's 100-2000 ms range
 *  (garbage degrades to the 600 ms shared default; the renderer mirror of the
 *  store/ipc-core clamps - a garbage overlayPollMs must degrade to 600 in BOTH
 *  the store and the renderer, never a store/renderer split). */
export function clampOverlayPollMs(v: unknown): number {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : OVERLAY_POLL_MS_DEFAULT;
  return Math.min(OVERLAY_POLL_MS_MAX, Math.max(OVERLAY_POLL_MS_MIN, Math.round(n)));
}

/** M146: the compact ReLive/Shadowplay-style status indicator model. Video
 * recording wins when both capture modes are active, while replay-only mode
 * gets its own blue dot. The state is deliberately derived from
 * activeModes when present and falls back to the historical mode field for
 * older/mock engine envelopes. */
export type RecordingPillKind = 'recording' | 'replay' | 'saving' | 'error';
export interface RecordingPillView {
  visible: boolean;
  kind: RecordingPillKind | null;
}

export function recordingPillView(state: unknown): RecordingPillView {
  if (!state || typeof state !== 'object') {
    return { visible: false, kind: null };
  }
  const value = state as {
    running?: unknown;
    mode?: unknown;
    activeModes?: { video?: unknown; replay?: unknown } | null;
    startingModes?: { video?: unknown; replay?: unknown } | null;
    instantReplaySave?: { status?: unknown } | null;
  };
  const modes = value.activeModes;
  const starting = value.startingModes;
  const video = modes && typeof modes === 'object'
    ? modes.video === true
      || (starting && typeof starting === 'object' && starting.video === true)
      || value.running === true && value.mode === 'video'
    : (starting && typeof starting === 'object' && starting.video === true)
      || value.running === true && value.mode === 'video';
  const replay = modes && typeof modes === 'object'
    ? modes.replay === true
      || (starting && typeof starting === 'object' && starting.replay === true)
      || value.running === true && value.mode === 'replay'
    : (starting && typeof starting === 'object' && starting.replay === true)
      || value.running === true && value.mode === 'replay';
  // A full recording remains the strongest live state. Instant Replay save
  // progress/error then takes precedence over the ordinary replay dot, and
  // remains visible briefly even if the replay recorder has already stopped.
  const saveStatus = value.instantReplaySave?.status;
  if (video) return { visible: true, kind: 'recording' };
  if (saveStatus === 'saving') return { visible: true, kind: 'saving' };
  if (saveStatus === 'error') return { visible: true, kind: 'error' };
  if (!replay) return { visible: false, kind: null };
  const kind: RecordingPillKind = 'replay';
  return { visible: true, kind };
}

/** M6: the preset swatch labels (one per preset hex). */
export const OVERLAY_COLOR_LABELS: Record<string, string> = {
  '#ffffff': 'White',
  '#ffe600': 'Yellow',
  '#00ff88': 'Green',
  '#00d5ff': 'Cyan',
  '#ff9500': 'Orange',
  '#ff3b30': 'Red',
  '#ff2dd4': 'Magenta',
};

export function isValidOverlayPosition(v: unknown): v is OverlayPosition {
  return typeof v === 'string' && (OVERLAY_POSITIONS as readonly string[]).includes(v);
}

/** M6: whether v is one of the canonical overlay stat ids. */
export function isValidOverlayStat(v: unknown): v is string {
  return typeof v === 'string' && (OVERLAY_STAT_IDS as readonly string[]).includes(v);
}

/** M10a: the canonical Graphics-API field labels (the ONLY strings the api
 *  field may ever show - 'DX12' / 'VULKAN' / 'DX11' / 'DX10' / 'DX9' /
 *  'OGL'; the ids are the detector contract of src/main/foreground-api.js;
 *  M10b added 'dx9' - the League-of-Legends (DirectX 9) detection; M12 added
 *  'dx10' - the DirectX-10 detection completeness).
 *  The native RTSS provider maps legacy DirectDraw/DX8 to the stable 'other'
 *  class; the coarse 'dxgi' / 'd3d9' / 'other' classes remain supported for
 *  the fallback provider. The foreground module detector remains authoritative
 *  for fine-grained labels when the provider does not expose an API id. */
export const OVERLAY_API_LABELS: Record<string, string> = {
  dx12: 'DX12',
  vulkan: 'VULKAN',
  dx11: 'DX11',
  dx10: 'DX10',
  dx9: 'DX9',
  opengl: 'OGL',
  dxgi: 'DXGI',
  d3d9: 'DX9',
  other: 'OTHER',
};

/** M10a: the display label for a detected api id - null for null/unknown
 *  (the API row stays EMPTY - never '-', never a raw id). Input ids are
 *  accepted case-insensitively because RTSS and legacy detectors may expose
 *  either the lowercase internal id or an already-uppercase API token. */
export function apiLabelOf(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const key = v.trim().toLowerCase().replace(/[^a-z0-9]+/g, '');
  const aliases: Record<string, string> = {
    vk: 'vulkan',
    ogl: 'opengl',
    directx9: 'dx9',
    directx10: 'dx10',
    directx11: 'dx11',
    directx12: 'dx12',
    d3d9: 'dx9',
    d3d12: 'dx12',
    d3d11: 'dx11',
    d3d10: 'dx10',
  };
  return OVERLAY_API_LABELS[aliases[key] ?? key] ?? null;
}

/**
 * M6: normalize a raw overlayStats value - an array of KNOWN ids, deduped
 * (order preserved); absent/garbage -> the DEFAULT set (M17g: the user's
 * 11 ON / the others OFF - the M6 full-set default FLIPS; the stock
 * overlay now shows the user's set). The renderer mirror of the main-side
 * normalize (profile-store.js owns the persisted truth).
 * M16 (B1): this mirror deliberately does NOT union the ids the canonical
 * list gained in M16 onto a trimmed array - the overlay renders whatever
 * stats main pushes, and a save-side union would resurrect a stat the user
 * just unchecked. The one-time upgrade of PERSISTED lists (the M15 ->
 * M16 migration) lives in the store's v2 -> v3 schema migration.
 */
export function normalizeOverlayStats(v: unknown): string[] {
  if (!Array.isArray(v)) return [...OVERLAY_STATS_DEFAULT];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const id of v) {
    if (isValidOverlayStat(id) && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  return out;
}

/** Layout v2: the HUD categories, in their historical order. */
export const OVERLAY_ROW_CATEGORIES = ['fps', 'frametime', 'cpu', 'ram', 'gpu', 'vram', 'api'] as const;
export type OverlayRowCategory = (typeof OVERLAY_ROW_CATEGORIES)[number];
export type OverlayRowAlign = 'left' | 'center' | 'right';

/**
 * The maximum custom row label, in Unicode code points. 24 characters fits
 * the 336 px Arc Power panel heading at scale 1 with the stock 0.94 rem type
 * and leaves room for the renderer's own suffix (multi-GPU ordinal).
 */
export const OVERLAY_ROW_LABEL_MAX = 24;

/** One user-defined block of the HUD (normalized by overlay-layout-store.js). */
export interface OverlayRow {
  id: string;
  stats: string[];
  align: OverlayRowAlign;
  gap: number;
  offset: { x: number; y: number };
  /** Optional custom heading. Absent means the renderer's stock heading. */
  label?: string;
}

/**
 * Normalize a custom row label. Plain text only: control characters and the
 * RTSS/format reserved characters (<>{} and zero-width marks) become spaces,
 * internal whitespace collapses, the value trims, and the result is capped at
 * OVERLAY_ROW_LABEL_MAX code points. Blank input returns null (use stock).
 */
export function normalizeOverlayRowLabel(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2060-\u2069\ufeff]/g, ' ')
    .replace(/[<>{}]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return null;
  return Array.from(cleaned).slice(0, OVERLAY_ROW_LABEL_MAX).join('');
}

/** The single stat -> HUD line mapping shared by the HUD and the editor. */
const OVERLAY_STAT_CATEGORY: Record<string, OverlayRowCategory> = {
  'fps': 'fps', 'fps-avg': 'fps', 'fps-01pct-low': 'fps', 'fps-1pct-low': 'fps', 'fps-99pct': 'fps', frametime: 'frametime',
  'cpu-util': 'cpu', 'cpu-clock': 'cpu', 'cpu-temp': 'cpu', 'cpu-power': 'cpu',
  'memory-util': 'ram',
  'gpu-util': 'gpu', 'gpu-clock': 'gpu', 'gpu-voltage': 'gpu', 'gpu-temp': 'gpu', 'gpu-power': 'gpu', 'gpu-fan': 'gpu',
  'gpu-mem-clock': 'vram', 'gpu-vram': 'vram', 'gpu-vram-temp': 'vram',
  api: 'api',
};

/** The first custom label each HUD category owns (undefined = stock). */
export function overlayRowLabels(value: unknown): Partial<Record<OverlayRowCategory, string>> {
  const labels: Partial<Record<OverlayRowCategory, string>> = {};
  const claimed = new Set<OverlayRowCategory>();
  for (const row of normalizeOverlayRows(value)) {
    const categories: OverlayRowCategory[] = [];
    for (const stat of row.stats) {
      const category = overlayCategoryOfStat(stat);
      if (category && !claimed.has(category) && !categories.includes(category)) categories.push(category);
    }
    if (categories.length === 0) continue;
    for (const category of categories) {
      claimed.add(category);
      if (row.label) labels[category] = row.label;
    }
  }
  return labels;
}

/** The HUD line a stat renders in, or null for an unknown id. */
export function overlayCategoryOfStat(stat: string): OverlayRowCategory | null {
  return typeof stat === 'string' ? OVERLAY_STAT_CATEGORY[stat] ?? null : null;
}

/** Tolerant reader for the pushed rows field (a malformed layout never
 *  reaches the HUD: the push normalizes it, and this gate must not throw). */
export function normalizeOverlayRows(value: unknown): OverlayRow[] {
  if (!Array.isArray(value)) return [];
  const rows: OverlayRow[] = [];
  for (const item of value.slice(0, 12)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const row = item as Record<string, unknown>;
    if (!Array.isArray(row.stats)) continue;
    const stats: string[] = [];
    for (const stat of row.stats) {
      if (typeof stat === 'string' && overlayCategoryOfStat(stat) && !stats.includes(stat)) stats.push(stat);
      if (stats.length >= 32) break;
    }
    const offset = row.offset && typeof row.offset === 'object' && !Array.isArray(row.offset)
      ? row.offset as Record<string, unknown>
      : null;
    const clamp = (n: unknown, min: number, max: number): number => {
      const number = typeof n === 'number' && Number.isFinite(n) ? n : 0;
      return Math.min(max, Math.max(min, number));
    };
    const label = normalizeOverlayRowLabel(row.label);
    const normalized: OverlayRow = {
      id: typeof row.id === 'string' && row.id ? row.id : 'row' + (rows.length + 1),
      stats,
      align: row.align === 'center' || row.align === 'right' ? row.align : 'left',
      gap: clamp(row.gap, 0, 64),
      offset: { x: clamp(offset?.x, -2048, 2048), y: clamp(offset?.y, -2048, 2048) },
    };
    if (label !== null) normalized.label = label;
    rows.push(normalized);
  }
  // Frametime is its own row category now. Older layouts carried it inside
  // the FPS row; split it out once so the chart has a real, reorderable row
  // instead of riding inside FPS.
  if (rows.some((row) => row.stats.includes('frametime') && row.stats.length > 1)) {
    const cleaned: OverlayRow[] = [];
    let insertAt = -1;
    for (const row of rows) {
      const hadFrametime = row.stats.includes('frametime');
      if (hadFrametime && insertAt < 0) insertAt = cleaned.length;
      const stats = row.stats.filter((stat) => stat !== 'frametime');
      if (stats.length > 0) cleaned.push({ ...row, stats });
    }
    if (insertAt < 0) insertAt = cleaned.length;
    let id = 'frametime';
    let suffix = 2;
    while (cleaned.some((row) => row.id === id)) {
      id = 'frametime-' + suffix;
      suffix += 1;
    }
    cleaned.splice(insertAt, 0, { id, stats: ['frametime'], align: 'left', gap: 0, offset: { x: 0, y: 0 } });
    return cleaned;
  }
  return rows;
}

export interface OverlayRowPlacement {
  order: number;
  align: OverlayRowAlign;
  gap: number;
  offset: { x: number; y: number };
}

export interface OverlayRowPlan {
  /** False for a v1/flat payload: the HUD keeps its untouched layout. */
  active: boolean;
  /** True when the plan differs from the canonical stack (divider off). */
  custom: boolean;
  placements: Record<OverlayRowCategory, OverlayRowPlacement>;
}

function canonicalPlacements(): Record<OverlayRowCategory, OverlayRowPlacement> {
  return Object.fromEntries(OVERLAY_ROW_CATEGORIES.map((category, index) => [category, {
    order: index, align: 'left' as const, gap: 0, offset: { x: 0, y: 0 },
  }])) as Record<OverlayRowCategory, OverlayRowPlacement>;
}

/**
 * Map the rows onto the six HUD lines. A category belongs to the first row
 * that names one of its stats; a row's gap applies once, before its first
 * line. Unknown/duplicate categories are ignored.
 */
export function overlayRowPlan(value: unknown): OverlayRowPlan {
  const rows = normalizeOverlayRows(value);
  const placements = canonicalPlacements();
  if (rows.length === 0) return { active: false, custom: false, placements };
  const claimed = new Set<OverlayRowCategory>();
  let order = 0;
  for (const row of rows) {
    const categories: OverlayRowCategory[] = [];
    for (const stat of row.stats) {
      const category = overlayCategoryOfStat(stat);
      if (category && !claimed.has(category) && !categories.includes(category)) categories.push(category);
    }
    if (categories.length === 0) continue;
    categories.forEach((category, index) => {
      claimed.add(category);
      placements[category] = {
        order,
        align: row.align,
        gap: index === 0 ? row.gap : 0,
        offset: { ...row.offset },
      };
    });
    order += 1;
  }
  // Categories no row names keep their canonical slot after the plan.
  let fallbackOrder = order;
  OVERLAY_ROW_CATEGORIES.forEach((category) => {
    if (!claimed.has(category)) {
      placements[category] = { order: fallbackOrder, align: 'left', gap: 0, offset: { x: 0, y: 0 } };
      fallbackOrder += 1;
    }
  });
  const custom = OVERLAY_ROW_CATEGORIES.some((category, index) => {
    const placement = placements[category];
    return placement.order !== index || placement.align !== 'left' || placement.gap !== 0
      || placement.offset.x !== 0 || placement.offset.y !== 0;
  });
  return { active: true, custom, placements };
}

/** M6: whether v is a valid 6-digit hex color (the ipc-core + store
 *  validation mirror; the type=color input always yields this shape). */
export function isValidOverlayColor(v: unknown): v is string {
  return typeof v === 'string' && /^#[0-9a-fA-F]{6}$/.test(v);
}

/** Clamp and snap a scale value to the RTSS quarter-size grid. */
export function clampOverlayScale(v: unknown): number {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : 1;
  const clamped = Math.min(OVERLAY_SCALE_MAX, Math.max(OVERLAY_SCALE_MIN, n));
  return Math.round(clamped / OVERLAY_SCALE_STEP) * OVERLAY_SCALE_STEP;
}

/** The telemetry fields the overlay lines read (a subset of TelemetrySample). */
export interface OverlaySample {
  utilPct?: number | null;
  /** M4-I: the OS GPU-utilization counter - the fallback when the native
   *  device-wide utilPct is absent (the no-Intel/vendor shape). */
  gpuUtilPct?: number | null;
  gpuClockMhz?: number | null;
  memClockMhz?: number | null;
  gpuMemUsedBytes?: number | null;
  gpuMemorySource?: 'dedicated' | 'shared' | null;
  tempC?: number | null;
  powerW?: number | null;
  fanRpm?: number[] | null;
  cpuUtilPct?: number | null;
  cpuFreqMhz?: number | null;
  cpuFreqSource?: import('../types.ts').TelemetrySample['cpuFreqSource'];
  cpuTempC?: number | null;
  /** M13: the CPU package wattage (watts - the PowerMeter / MSR RAPL
   *  source, already carried by the telemetry; the CPU-row watt field
   *  after the temp, toFixed(1) - the GPU watt format). */
  cpuPowerW?: number | null;
  /** M14: the system-wide USED RAM in bytes (GlobalMemoryStatusEx ->
   *  ullTotalPhys - ullAvailPhys - the Memory row's source; the explicit
   *  memoryUsedBytes parameter wins when both are present). The M12
   *  memoryUtilPct percent field is REPLACED by this. */
  memoryUsedBytes?: number | null;
  /** M16: the GPU voltage (volts - the GPU-row voltage field's source
   *  between the temp and the power fields; the mock emits 0.652, the real
   *  backend reads gpuVoltage telemetry). */
  gpuVoltageV?: number | null;
  /** M16: the VRAM temperature (°C - the VRAM row's trailing field; the
   *  mock emits tempCBase + 8, the real backend reads vramCurrentTemp). */
  vramTempC?: number | null;
}

export interface OverlayLines {
  fpsLine: string;
  cpuLine: string;
  /** M12: the Memory row (the memory-util stat; '' when the stat is off).
   *  M13: the row label reads 'RAM'. */
  memoryLine: string;
  gpuLine: string;
  /** M12: the VRAM row (the gpu-vram stat - the field LEFT the GPU row and
   *  now feeds this standalone row; '' when the stat is off). M16: the
   *  mem-clock field LEFT the GPU row too and LEADS this row, followed by
   *  the VRAM usage + the VRAM temperature ('MemClock;VRAM;VramTEMP' - the
   *  user's requested order). */
  vramLine: string;
  /** M13: the standalone Graphics-API row (the api field LEFT the fpsLine
   *  and now feeds this row between the VRAM row and the frametime strip).
   *  'DX12' or '' - the M10a vanish rule: EMPTY when the api is
   *  null/unknown or the api stat is off, never a '-'. */
  apiLine: string;
  /** M18/M19b: the SIX labeled-row labels (the header-divider column
   *  source). The cpu/gpu entries carry the M17b chip-name labels when
   *  enabled, the stock prefixes otherwise (the same cpuPrefix/gpuPrefix
   *  the lines render); fps/memory/vram are the fixed 'FPS' / 'RAM' /
   *  'VRAM'; the api entry remains the fixed 'API' label for the divider
   *  column, while apiLine contains only its value. The renderer measures
   *  the max label length from these and sets the --overlay-label-w CSS
   *  var (in ch) per render. */
  labels: { fps: string; cpu: string; memory: string; gpu: string; vram: string; api: string };
  /** M6: the frametime stat is enabled - the stat is NOT a line, it feeds
   *  the canvas strip; the renderer shows/hides the strip by this flag. */
  frametimeEnabled: boolean;
}

/** A finite number or null (the honest degrade for every field). */
function numOrNull(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

/** Compact estimate indicator, only for a valid positive clock. */
export function cpuClockEstimateMarker(value: number | null | undefined, source: import('../types.ts').TelemetrySample['cpuFreqSource']): string {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    && (source === 'pdh-estimate' || source === 'power-information' || source === 'registry-base') ? '~' : '';
}

/** One field: '42%' / '4.3GHz' / '-'. Null drops the unit with the value. */
function unit(v: number | null, fmt: (n: number) => string, suffix: string): string {
  return v === null ? '-' : `${fmt(v)}${suffix}`;
}

/**
 * Build the overlay lines from one telemetry sample + the latest FPS (the
 * 1 s fps-poll result) + the ENABLED stats (M6 - an absent stats value
 * means the DEFAULT set - M17g: the user's 11 ON / the others OFF, the M6
 * full-set default FLIPS) + the latest percentile stats
 * (M7a/M12 - the low1Pct / low01Pct / avgFps / p99 numbers from the same
 * fps poll, null until the sampler's frame floors) + the api id + the RAM
 * utilization. Every enabled field degrades honestly to '-':
 *   fpsLine: 'FPS   60  AVG 58  1% 52  0.1% 40  99% 58' - the
 *     FPS field rounds like the Monitoring tile and renders 'FPS   -' for
 *     null, non-finite or <= 0 fps (0 is the DXGI no-signal shape - not a
 *     real frame rate); the AVG / 1% / 0.1% / 99% fields
 *     render '-' when their numbers are null (the honest degrade - never
 *     a stale value); each field vanishes with its stat; '' when all five
 *     are off (M13: the api field LEFT this row - the six FPS-row stats
 *     became five);
 *   cpuLine: 'CPU   42%  4.3GHz  61°C  125.5W' (Util / Clock via ghzFreq /
 *     Temp / Wattage with ONE decimal (toFixed(1) - the GPU watt format;
 *     M13) - each field vanishes with its stat; '' when all four are off);
 *   memoryLine: 'RAM   12.4GB' (M14 - the system-wide USED RAM in bytes
 *     via gbValue (decimal GB, one decimal - the VRAM row's format; the
 *     M12 memoryUtilPct percent is REPLACED); M13: the row label reads
 *     'RAM' - the stat id stays 'memory-util'; '' when the memory-util
 *     stat is off);
 *   gpuLine: 'GPU   42%  2500MHz  65°C  0.652V  38.8W  1030RPM'
 *     (Util / Core clock / Temp / Voltage (volts with 3 decimals - M16,
 *     the amended shape: the voltage field rides INSIDE the GPU row
 *     between the temp and the power fields) / Power with ONE decimal
 *     (toFixed(1) - 38.8) / Fan (first RPM of the array) - each field
 *     vanishes with its stat; '' when all six are off; M16: the MEM-CLOCK
 *     field LEFT this row - it leads the VRAM row now);
 *   vramLine: 'VRAM  2187MHz  3.0GB  73°C' (M16 - the mem-clock field
 *     LEADS (gpu-mem-clock), then the VRAM usage (gpu-vram via gbValue),
 *     then the VRAM temperature (gpu-vram-temp); '' when ALL three stats
 *     are off);
 *   apiLine: 'DX12' (M13: the standalone Graphics-API row; the api
 *     field LEFT the fpsLine and now renders its own row between the VRAM
 *     row and the frametime strip. EMPTY when the api is null/unknown or
 *     the api stat is off - "if it's none, it won't display anything",
 *     never a '-'; only the canonical labels ever render (apiLabelOf)).
 *     The API value has no row-label padding; labels.api remains available
 *     for the divider column.
 * M7a (fix 3): the 'CPU '/'GPU ' row label is NOT baked into any field -
 * it is prefixed ONCE to the first field when the row is non-empty
 * ('CPU   61°C' for a temp-only row - never a bare '61°C') and padded to
 * the max label length (M19b: label.padEnd(maxLabelLen) + '  ' - the
 * two-space separator; the already-4-ch 'VRAM' label only gains the
 * separator - 'VRAM  '; the shorter labels pad - 'FPS   ' / 'CPU   ' /
 * 'RAM   ' / 'GPU   '). M19b: the separator FLIPS to TWO spaces -
 * `label.padEnd(maxLabelLen) + '  ' + fields` - every value starts at
 * maxLabelLen + 2 ch (the divider-to-value gap).
 * The Memory / VRAM labels ride the same rule.
 * M13 (the M2 explicit move): the api parameter (the foreground-window
 * Graphics-API badge) feeds the STANDALONE apiLine - the fpsLine carries
 * no api field anymore.
 * M17b (2c): the optional opts parameter carries the chip-name row labels
 * ({ chipLabels: { cpu, gpu } } - the pure chip-label cut-downs from the
 * renderer's boot names fetch). A non-empty label REPLACES the stock
 * 'CPU '/'GPU ' prefix ONLY (the field order is untouched - the label is
 * the row prefix, never a field); absent/empty -> the stock prefixes (all
 * existing pins stay green).
 */
export interface OverlayLinesOpts {
  /** M17b: the chip-name row labels (null/absent -> the stock prefixes). */
  chipLabels?: { cpu?: string | null; gpu?: string | null };
  /** Shared overlay temperature unit; telemetry samples remain Celsius. */
  temperatureUnit?: OverlayTemperatureUnit;
  /** M154: the renderer-wide label column width. Primary and secondary GPU
   * rows pass the same width so a long chip label cannot move the divider
   * without moving every value column with it. */
  labelWidth?: number;
}

export function overlayLines(sample: OverlaySample | null | undefined, fps: number | null | undefined, stats?: unknown, low1Pct?: number | null, p99?: number | null, api?: string | null, avgFps?: number | null, low01Pct?: number | null, memoryUsedBytes?: number | null, opts?: OverlayLinesOpts): OverlayLines {
  const s = sample ?? {};
  // M17b (2c): the chip-name row labels - a non-empty label replaces the
  // stock prefix (the renderer passes them when the overlayChipNames
  // setting is on); absent/empty -> 'CPU '/'GPU ' (the stock rows).
  const cpuPrefix = typeof opts?.chipLabels?.cpu === 'string' && opts.chipLabels.cpu.length > 0 ? opts.chipLabels.cpu : 'CPU';
  const gpuPrefix = typeof opts?.chipLabels?.gpu === 'string' && opts.chipLabels.gpu.length > 0 ? opts.chipLabels.gpu : 'GPU';
  // M6: the percentage formatter ROUNDS to whole percents (
  // decimals complaint - the real OS GPUEngine counter is a float
  // 42.12345678... and the raw digits used to show in the overlay; the
  // mock emits 42 so the old pins never caught it).
  const pct = (v: number | null): string => (v === null ? '-' : `${Math.round(v)}%`);
  const enabled = new Set(normalizeOverlayStats(stats));
  const cpuUtil = numOrNull(s.cpuUtilPct);
  const cpuFreqMhz = numOrNull(s.cpuFreqMhz);
  const cpuTemp = numOrNull(s.cpuTempC);
  const cpuPower = numOrNull(s.cpuPowerW);
  // Prefer the native device-wide activity counter. The WMI GPUEngine
  // aggregate is useful as a fallback for vendor lanes and driver builds
  // that do not provide utilPct, but can under-report a busy Intel adapter
  // when it only exposes a subset of engine activity.
  const gpuUtil = numOrNull(s.utilPct) ?? numOrNull(s.gpuUtilPct);
  const gpuClock = numOrNull(s.gpuClockMhz);
  const memClock = numOrNull(s.memClockMhz);
  const vram = numOrNull(s.gpuMemUsedBytes);
  const vramTemp = numOrNull(s.vramTempC);
  const gpuVoltage = numOrNull(s.gpuVoltageV);
  const gpuTemp = numOrNull(s.tempC);
  const power = numOrNull(s.powerW);
  const fan = Array.isArray(s.fanRpm) ? numOrNull(s.fanRpm[0]) : null;
  const fpsNum = numOrNull(fps);
  const avg = numOrNull(avgFps);
  const low1 = numOrNull(low1Pct);
  const low01 = numOrNull(low01Pct);
  const p99num = numOrNull(p99);
  // M14: the explicit memoryUsedBytes parameter wins; the sample's field
  // is the fallback (the renderer passes the telemetry field explicitly).
  const memoryUsed = numOrNull(memoryUsedBytes ?? s.memoryUsedBytes);
  // M7a/M12: the FPS row builds from its FIVE enabled stats in fixed
  // order - the first field is the bare frame rate, then ' AVG <round>' +
  // ' 1% <round>' + ' 0.1% <round>' + ' 99% <round>' (each
  // field carries its leading two-space separator, exactly like the plan
  // pins; M13: the api badge LEFT this row and renders its own standalone
  // apiLine below). The numeric fields round to whole numbers and render
  // '-' when null (the sampler's honest degrade before its frame floors).
  // M19: the 'FPS' row label is NO LONGER baked into the first field -
  // the row assembles through the padded-label rule below, so the FPS row
  // follows the SAME label-once rule as the CPU/GPU rows (a row with the
  // fps stat off but a percentile stat on still shows the 'FPS' header -
  // the M7a fix-3 shape, uniformly applied). All five off -> ''.
  const fpsFields: string[] = [];
  if (enabled.has('fps')) {
    fpsFields.push(fpsNum !== null && fpsNum > 0 ? `${Math.round(fpsNum)}` : '-');
  }
  if (enabled.has('fps-avg')) fpsFields.push(`AVG ${avg === null ? '-' : Math.round(avg)}`);
  if (enabled.has('fps-1pct-low')) fpsFields.push(`1% ${low1 === null ? '-' : Math.round(low1)}`);
  if (enabled.has('fps-01pct-low')) fpsFields.push(`0.1% ${low01 === null ? '-' : Math.round(low01)}`);
  if (enabled.has('fps-99pct')) fpsFields.push(`99% ${p99num === null ? '-' : Math.round(p99num)}`);
  // M6: each line builds from its ENABLED stats only - a stat off -> its
  // field vanishes; ALL of a line's stats off -> the line writes '' (the
  // renderer KEEPS the fixed div and only empties it - never removed).
  // M7a (fix 3): the fields carry NO baked 'CPU '/'GPU ' prefix - the row
  // label prefixes the FIRST field once when the row is non-empty (the
  // label can never ride away with the util stat again).
  const cpuFields: string[] = [];
  if (enabled.has('cpu-util')) cpuFields.push(pct(cpuUtil));
  if (enabled.has('cpu-clock')) cpuFields.push(cpuClockEstimateMarker(cpuFreqMhz, s.cpuFreqSource) + unit(cpuFreqMhz, (n) => ghzFreq(n), 'GHz'));
  // M17b: the temp fields round to whole degrees (Math.round - the AMD
  // SMN die temp is 0.125 °C/LSB, so 60.5 renders '61°C', never '60.5°C').
  if (enabled.has('cpu-temp')) cpuFields.push(formatOverlayTemperature(cpuTemp, opts?.temperatureUnit));
  // M13: the CPU wattage - after the temp, toFixed(1) (the GPU watt format).
  if (enabled.has('cpu-power')) cpuFields.push(unit(cpuPower, (n) => n.toFixed(1), 'W'));
  // M14: the Memory row - the memory-util stat only ('RAM 12.4GB' - the
  // M13 row label + the gbValue decimal-GB format; the honest '-' when
  // the field is null); '' when the stat is off.
  const memoryFields = enabled.has('memory-util') ? [unit(memoryUsed, (n) => gbValue(n), 'GB')] : [];
  const gpuFields: string[] = [];
  if (enabled.has('gpu-util')) gpuFields.push(pct(gpuUtil));
  if (enabled.has('gpu-clock')) gpuFields.push(unit(gpuClock, (n) => String(n), 'MHz'));
  if (enabled.has('gpu-temp')) gpuFields.push(formatOverlayTemperature(gpuTemp, opts?.temperatureUnit));
  // M16: the GPU voltage - a GPU-row field between the temp and the power
  // fields (volts with 3 decimals - the mock 0.652 reads '0.652V'; the
  // honest '-' when null). The amended shape: NO standalone Voltage row.
  if (enabled.has('gpu-voltage')) gpuFields.push(unit(gpuVoltage, (n) => n.toFixed(3), 'V'));
  if (enabled.has('gpu-power')) gpuFields.push(unit(power, (n) => n.toFixed(1), 'W'));
  if (enabled.has('gpu-fan')) gpuFields.push(unit(fan, (n) => String(n), 'RPM'));
  // M16: the VRAM row - the mem-clock field LEADS, then the VRAM usage, then
  // the VRAM temperature (the user's requested 'MemClock;VRAM;VramTEMP'
  // order). Each field vanishes with its stat; the row writes '' only when
  // ALL THREE are off.
  const vramFields: string[] = [];
  if (enabled.has('gpu-mem-clock')) vramFields.push(unit(memClock, (n) => String(n), 'MHz'));
  // A shared-memory source is only a meaningful overlay row when its live
  // usage value exists. Do not show a misleading "Shared GPU Memory -" row
  // during an unavailable shared-memory interval. Dedicated VRAM retains its
  // established '-' degrade.
  if (enabled.has('gpu-vram') && (s.gpuMemorySource !== 'shared' || isUsableGpuMemoryBytes(vram))) {
    vramFields.push(unit(vram, (n) => gbValue(n), 'GB'));
  }
  if (enabled.has('gpu-vram-temp')) vramFields.push(formatOverlayTemperature(vramTemp, opts?.temperatureUnit));
  // M18/M19b: the header-divider column labels - the SIX labeled rows (the
  // cpu/gpu entries carry the chip labels when enabled); M19b: the api
  // entry joins - the API row is the SIXTH labeled row of the divider
  // column (the M18 headerless decision REVERSED).
  const labels = { fps: 'FPS', cpu: cpuPrefix, memory: 'RAM', gpu: gpuPrefix, vram: gpuMemoryLabel(s.gpuMemorySource), api: 'API' };
  // M13: the standalone Graphics-API row - the api field LEFT the fpsLine.
  // M19b: the row builds through the SAME labeledRow rule as the other
  // five - the 'API' label padded to the max label length + the two-space
  // separator, so its value aligns with the divider column. The M10a
  // vanish rule is preserved: EMPTY ('' - the labeledRow empty degrade)
  // when the api is null/unknown ("if it's none, it won't display
  // anything" - never a '-', never a raw id) or the api stat is off.
  const apiFields: string[] = [];
  if (enabled.has('api')) {
    const badge = apiLabelOf(api);
    if (badge !== null) apiFields.push(badge);
  }
  // M19/M19b (the divider alignment - ONE rule): every NON-EMPTY row's
  // label is padded to the max label length with a TWO-space separator
  // after it (`label.padEnd(maxLabelLen) + '  ' + fields`), so EVERY
  // value starts at `maxLabelLen + 2 ch` - 2ch RIGHT of the divider's
  // left edge (the divider sits at maxLabelLen + 0.75ch, so the value-to-
  // divider gap is ~1.25ch; the rows are white-space:pre + monospace, so
  // space-padding is byte-exact). The empty-row degrade ('' when all
  // fields off) stays '' - no padding on an empty line. The `labels`
  // field itself stays UNPADDED (the renderer's --overlay-label-w column
  // var + the divider position derive from the raw lengths).
  const requestedLabelWidth = typeof opts?.labelWidth === 'number' && Number.isFinite(opts.labelWidth)
    ? Math.max(0, Math.ceil(opts.labelWidth))
    : 0;
  // Only rows with at least one enabled field occupy a value column. A
  // disabled CPU/GPU row must not widen the other rows just because its
  // optional chip label is long; the renderer passes this same width to the
  // primary and every secondary formatter before positioning the divider.
  const maxLabelLen = Math.max(
    4,
    requestedLabelWidth,
    fpsFields.length > 0 ? labels.fps.length : 0,
    cpuFields.length > 0 ? labels.cpu.length : 0,
    memoryFields.length > 0 ? labels.memory.length : 0,
    gpuFields.length > 0 ? labels.gpu.length : 0,
    vramFields.length > 0 ? labels.vram.length : 0,
    apiFields.length > 0 ? labels.api.length : 0,
  );
  const labeledRow = (label: string, fields: string[]): string =>
    fields.length === 0 ? '' : `${label.padEnd(maxLabelLen)}  ${fields.join('  ')}`;
  const fpsLine = labeledRow(labels.fps, fpsFields);
  // M17b (2c): the chip-name label replaces the stock 'CPU ' prefix ONLY -
  // the field order is untouched.
  const cpuLine = labeledRow(labels.cpu, cpuFields);
  const memoryLine = labeledRow(labels.memory, memoryFields);
  // M17b (2c): the chip-name label replaces the stock 'GPU ' prefix ONLY -
  // the field order is untouched.
  const gpuLine = labeledRow(labels.gpu, gpuFields);
  const vramLine = labeledRow(labels.vram, vramFields);
  const apiLine = apiFields.join('  ');
  return { fpsLine, cpuLine, memoryLine, gpuLine, vramLine, apiLine, labels, frametimeEnabled: enabled.has('frametime') };
}

/**
 * The frametime value for the polyline series. Passthrough when frameTimeMs
 * is a finite number > 0 (the RID_MOCK_FPS=1 16.7ms shape); else 1000 / fps
 * when fps is a finite number > 0, rounded to TWO decimals (1000/60 =
 * 16.666.. -> 16.67 - M6-amd2: the frametime NUMBER shows max 2 decimals;
 * the pre-amendment ONE-decimal rounding (16.7) moved to the format step);
 * else null (nothing drawn). The fps-0 guard: the real DXGI adapter returns
 * fps: 0 on its no-signal paths, and 1000/0 = Infinity would poison the
 * series + the canvas scaling - it must never enter.
 */
export function deriveFrameTimeMs(fps: number | null | undefined, frameTimeMs: number | null | undefined): number | null {
  if (typeof frameTimeMs === 'number' && Number.isFinite(frameTimeMs) && frameTimeMs > 0) {
    return frameTimeMs;
  }
  if (typeof fps === 'number' && Number.isFinite(fps) && fps > 0) {
    return Math.round((1000 / fps) * 100) / 100;
  }
  return null;
}

/**
 * M6-amd2: format a derived frame time for the overlay's value line -
 * MAXIMUM 2 decimals, NEVER padded ('16.67ms', '16.7ms' - never
 * '16.70ms'; the passthrough 16.7 stays '16.7ms'). Honest '-' when
 * there is no data (null / non-finite / <= 0 - the fps-0 guard shape).
 * M18: the unit is GLUED to the number (no space - the frametime value
 * follows the glued-unit rule like every other value).
 */
export function formatFrametime(ft: number | null | undefined): string {
  if (typeof ft !== 'number' || !Number.isFinite(ft) || ft <= 0) return '-';
  return `${Math.round(ft * 100) / 100}ms`;
}
