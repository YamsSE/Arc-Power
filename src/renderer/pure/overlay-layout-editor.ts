// Overlay layout v2 editor helpers (pure, DOM-free).
//
// The persisted rows are the truth; these helpers only shape the in-editor
// document. They never validate for storage (overlay-layout-store.js owns the
// normalization) but they keep the editor's own mutations in bounds so the
// preview and the saved payload cannot drift.

import {
  OVERLAY_ROW_CATEGORIES,
  normalizeOverlayRowLabel,
  overlayCategoryOfStat,
  type OverlayRow,
  type OverlayRowAlign,
  type OverlayRowCategory,
} from './overlay.ts';

/** Every stat a category can own, in the HUD's field order. */
export const OVERLAY_ROW_CATEGORY_STATS: Record<OverlayRowCategory, readonly string[]> = {
  fps: ['fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct'],
  cpu: ['cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power'],
  ram: ['memory-util'],
  // M25/Phase A: the renderer emits gpu-temp before gpu-voltage, so the
  // editor's canonical order follows the shipped visual.
  gpu: ['gpu-util', 'gpu-clock', 'gpu-temp', 'gpu-voltage', 'gpu-power', 'gpu-fan'],
  vram: ['gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp'],
  api: ['api'],
  frametime: ['frametime'],
};

/** The stats a freshly created row starts with, per HUD category. */
export const OVERLAY_ROW_DEFAULT_STATS: Record<OverlayRowCategory, string[]> = {
  fps: ['fps'],
  cpu: ['cpu-util', 'cpu-temp'],
  ram: ['memory-util'],
  gpu: ['gpu-util', 'gpu-temp'],
  vram: ['gpu-vram'],
  api: ['api'],
  frametime: ['frametime'],
};

/** The canonical category order of the historical six-line HUD. */
export function overlayRowCategories(row: OverlayRow): OverlayRowCategory[] {
  const present = new Set<OverlayRowCategory>();
  for (const stat of row.stats) {
    const category = overlayCategoryOfStat(stat);
    if (category) present.add(category);
  }
  return OVERLAY_ROW_CATEGORIES.filter((category) => present.has(category));
}

/** Snap a drag delta to the 8 px grid (the overlay margin convention). */
export function snapOverlayOffset(offset: { x: number; y: number }, grid = 8): { x: number; y: number } {
  const snap = (value: number): number => {
    const snapped = Math.round(value / grid) * grid;
    return snapped === 0 ? 0 : snapped;
  };
  return { x: snap(offset.x), y: snap(offset.y) };
}

/** The store's accepted row-offset range (overlay-layout-store.js). */
export const OVERLAY_OFFSET_LIMIT = 2048;

/** Keep an offset inside the store's bound (or an explicit preview stage). */
export function clampOverlayOffset(
  offset: { x: number; y: number },
  bounds: { x: number; y: number } = { x: OVERLAY_OFFSET_LIMIT, y: OVERLAY_OFFSET_LIMIT },
): { x: number; y: number } {
  const clamp = (value: number, limit: number): number => Math.min(limit, Math.max(-limit, value));
  return { x: clamp(offset.x, bounds.x), y: clamp(offset.y, bounds.y) };
}

/** Drag one row by its snapped, clamped offset (the editor's pointer math). */
export function dragOverlayRow(
  rows: readonly OverlayRow[],
  id: string,
  start: { x: number; y: number },
  delta: { x: number; y: number },
  bounds?: { x: number; y: number },
): OverlayRow[] {
  return rows.map((row) => row.id === id
    ? { ...row, offset: clampOverlayOffset(snapOverlayOffset({ x: start.x + delta.x, y: start.y + delta.y }), bounds) }
    : row);
}

/** Build the initial v2 rows for a layout created from flat stats. */
export function rowsFromStats(stats: readonly string[]): OverlayRow[] {
  const present = new Set(stats);
  const rows: OverlayRow[] = [];
  for (const category of OVERLAY_ROW_CATEGORIES) {
    // Preserve EVERY enabled stat, not just the "new row" defaults: building a
    // layout from the current settings must not silently drop, for example,
    // fps-avg or cpu-clock.
    const selected = OVERLAY_ROW_CATEGORY_STATS[category].filter((stat) => present.has(stat));
    if (selected.length > 0) {
      rows.push({ id: category, stats: selected, align: 'left', gap: 0, offset: { x: 0, y: 0 } });
    }
  }
  return rows;
}

function uniqueId(rows: readonly OverlayRow[], base: string): string {
  let candidate = base || 'row';
  let suffix = 2;
  const used = new Set(rows.map((row) => row.id));
  while (used.has(candidate)) {
    candidate = base + '-' + suffix;
    suffix += 1;
  }
  return candidate;
}

/** Add a row for a category that has no row yet (undefined when it exists). */
export function addOverlayRow(rows: readonly OverlayRow[], category: OverlayRowCategory): OverlayRow[] {
  const taken = rows.some((row) => overlayRowCategories(row).includes(category));
  if (taken) return [...rows];
  return [...rows, {
    id: uniqueId(rows, category),
    stats: [...OVERLAY_ROW_DEFAULT_STATS[category]],
    align: 'left', gap: 0, offset: { x: 0, y: 0 },
  }];
}

export function removeOverlayRow(rows: readonly OverlayRow[], id: string): OverlayRow[] {
  if (rows.length <= 1) return [...rows];
  return rows.filter((row) => row.id !== id);
}

export function moveOverlayRow(rows: readonly OverlayRow[], id: string, delta: -1 | 1): OverlayRow[] {
  const index = rows.findIndex((row) => row.id === id);
  const target = index + delta;
  if (index < 0 || target < 0 || target >= rows.length) return [...rows];
  const next = [...rows];
  [next[index], next[target]] = [next[target], next[index]];
  return next;
}

/** Move one row to an absolute slot (the pointer-drag drop). */
export function moveOverlayRowTo(rows: readonly OverlayRow[], id: string, target: number): OverlayRow[] {
  const index = rows.findIndex((row) => row.id === id);
  if (index < 0) return [...rows];
  const slot = Math.min(rows.length - 1, Math.max(0, Math.floor(target)));
  if (slot === index) return [...rows];
  const next = [...rows];
  const [moved] = next.splice(index, 1);
  next.splice(slot, 0, moved);
  return next;
}

export function setOverlayRowAlign(rows: readonly OverlayRow[], id: string, align: OverlayRowAlign): OverlayRow[] {
  return rows.map((row) => row.id === id ? { ...row, align } : row);
}

export function setOverlayRowGap(rows: readonly OverlayRow[], id: string, gap: number): OverlayRow[] {
  const value = Number.isFinite(gap) ? Math.min(64, Math.max(0, Math.round(gap))) : 0;
  return rows.map((row) => row.id === id ? { ...row, gap: value } : row);
}

/** Set or clear a row's custom label (blank/whitespace clears to stock). */
export function setOverlayRowLabel(
  rows: readonly OverlayRow[],
  id: string,
  label: unknown,
): OverlayRow[] {
  const normalized = normalizeOverlayRowLabel(label);
  return rows.map((row) => {
    if (row.id !== id) return row;
    if (normalized === null) {
      const { label: _discarded, ...rest } = row;
      return rest;
    }
    return { ...row, label: normalized };
  });
}

/** Set one offset axis, clamped to the store's +/-2048 bound. */
export function setOverlayRowOffset(
  rows: readonly OverlayRow[],
  id: string,
  axis: 'x' | 'y',
  value: number,
): OverlayRow[] {
  const limit = OVERLAY_OFFSET_LIMIT;
  const next = Number.isFinite(value) ? Math.min(limit, Math.max(-limit, Math.round(value))) : 0;
  return rows.map((row) => row.id === id
    ? { ...row, offset: { ...row.offset, [axis]: next } }
    : row);
}

/** The flat stat mirror of a row document (one owner per stat). */
export function dedupeOverlayStats(rows: readonly OverlayRow[]): string[] {
  const seen = new Set<string>();
  const stats: string[] = [];
  for (const row of rows) for (const stat of row.stats) {
    if (!seen.has(stat)) {
      seen.add(stat);
      stats.push(stat);
    }
  }
  return stats;
}

/** A stable fingerprint of the editable layout fields (dirty detection). */
export function overlayDraftFingerprint(name: string, rows: readonly OverlayRow[]): string {
  return JSON.stringify({
    name: name.trim(),
    rows: rows.map((row) => ({
      id: row.id,
      stats: row.stats,
      align: row.align,
      gap: row.gap,
      offset: { x: row.offset.x, y: row.offset.y },
      label: row.label ?? null,
    })),
  });
}

/** Add a stat to a row, removing it from any other row (one owner per stat). */
export function addOverlayRowStat(rows: readonly OverlayRow[], id: string, stat: string): OverlayRow[] {
  if (!overlayCategoryOfStat(stat)) return [...rows];
  return rows.map((row) => {
    const stats = row.stats.filter((value) => value !== stat);
    if (row.id === id && !stats.includes(stat)) stats.push(stat);
    return { ...row, stats };
  }).filter((row) => row.id === id || row.stats.length > 0);
}

export function removeOverlayRowStat(rows: readonly OverlayRow[], id: string, stat: string): OverlayRow[] {
  return rows.map((row) => row.id === id ? { ...row, stats: row.stats.filter((value) => value !== stat) } : row);
}

/** Every stat id a row may offer (the canonical 21 ids, in HUD order). */
export const OVERLAY_EDITOR_STATS: readonly string[] = [
  'fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'frametime',
  'cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power',
  'memory-util',
  'gpu-util', 'gpu-clock', 'gpu-temp', 'gpu-voltage', 'gpu-power', 'gpu-fan',
  'gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp',
  'api',
];

/** Stats no row owns yet (the "add stat" choices). */
export function unusedOverlayStats(rows: readonly OverlayRow[]): string[] {
  const used = new Set(rows.flatMap((row) => row.stats));
  return OVERLAY_EDITOR_STATS.filter((stat) => !used.has(stat));
}
