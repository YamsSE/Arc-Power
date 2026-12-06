// Arc Power Overlay window sizing (pure, DOM-free).
//
// The panel stacks the category sections in ROW PLAN order:
//   fps (summary), frametime (chart), cpu, ram, gpu, vram, api.
// Each section carries its plan gap (a literal px margin), a transform offset,
// and a positive-Y flow reservation. A transform does not reserve flow space,
// so a positive Y offset grows the section's flow box by the same amount; the
// next section starts below the translated text instead of under it.
//
// The rule (CSS px, before the display DPI factor):
//   sectionHeights(category) = estimated rem-derived height for the enabled
//     stats and the live GPU count (secondary GPUs repeat GPU and VRAM);
//   height = (ARCPOWER_BASE_HEIGHT + deltaVsDefault) * scale
//            + sum(gaps) + padTop + sum(flowBottom);
//   width  = ARCPOWER_BASE_WIDTH * scale + padLeft + padRight;
//   padTop  = max(0, -first.offset.y)   (only the first section can use the
//             panel's top padding; a middle section's negative Y is clamped
//             to its real flow gap by the renderer);
//   flowBottom = max(0, offset.y) per section;
//   padLeft  = max(0, -min(offset.x));  padRight = max(0, max(offset.x)).
// Section heights scale with the HUD font; gap/offset values are literal px
// (the row plan stores CSS px), so they are added after the scale. The
// reference configuration (default stats, one GPU, canonical order, no
// gaps/offsets) stays at ARCPOWER_BASE_HEIGHT so a stock HUD does not resize.

import {
  OVERLAY_ROW_CATEGORIES,
  OVERLAY_STATS_DEFAULT,
  normalizeOverlayStats,
  overlayRowPlan,
  type OverlayRowAlign,
  type OverlayRowCategory,
} from './overlay.ts';

/** The reference Arc Power surface at scale 1.0 (CSS px). */
export const ARCPOWER_BASE_WIDTH = 336;
export const ARCPOWER_BASE_HEIGHT = 426;
/** The per-row and per-section estimates the old fixed grid used. */
export const ARCPOWER_ROW_HEIGHT = 21;
export const ARCPOWER_SECTION_OVERHEAD = 24;
/** The frametime card (heading + 3.15rem plot + padding) in CSS px. */
export const ARCPOWER_CHART_HEIGHT = 38;

/** The FPS summary rows, in the renderer's visual order. */
const ARCPOWER_SUMMARY_STATS: readonly string[] = ['fps-avg', 'fps-1pct-low', 'fps-01pct-low', 'fps-99pct', 'fps'];

export interface ArcPowerSectionLayout {
  category: OverlayRowCategory;
  order: number;
  align: OverlayRowAlign;
  gap: number;
  offset: { x: number; y: number };
  /** Estimated section height at scale 1 (0 = the section is not rendered). */
  height: number;
  /** Flow space reserved below for a positive Y transform (0 otherwise). */
  flowBottom: number;
}

export interface ArcPowerLayout {
  /** Rendered sections in plan order (height > 0 only). */
  sections: ArcPowerSectionLayout[];
  /** Literal px the panel must reserve above the stack (negative offsets). */
  padTop: number;
  /** Literal px the panel must reserve left of the content (negative offsets). */
  padLeft: number;
  /** Literal px the panel must reserve right of the content (positive offsets). */
  padRight: number;
  /** Window size in CSS px (scale applied; DPI is the caller's multiplier). */
  width: number;
  height: number;
}

export interface ArcPowerLayoutInput {
  stats: unknown;
  gpuCount: number;
  rows: unknown;
  scale: number;
}

function normalizedGpuCount(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.max(1, Math.min(32, Math.floor(value)));
}

function normalizedScale(value: number): number {
  // The persisted scale owner clamps to 0.5x..2x; mirror it so a direct
  // caller cannot size the window off the slider's range.
  if (!Number.isFinite(value) || value <= 0) return 1;
  return Math.min(2, Math.max(0.5, value));
}

/** Estimated height of every category section for the enabled stats. */
export function arcpowerSectionHeights(
  stats: unknown,
  gpuCount: number,
): Record<OverlayRowCategory, number> {
  const enabled = new Set(normalizeOverlayStats(stats));
  const gpus = normalizedGpuCount(gpuCount);
  const summaryRows = ARCPOWER_SUMMARY_STATS.filter((id) => enabled.has(id)).length;
  const cpuRows = (enabled.has('cpu-clock') ? 1 : 0)
    + (enabled.has('cpu-util') ? 1 : 0)
    + (enabled.has('cpu-power') || enabled.has('cpu-temp') ? 1 : 0);
  const gpuRows = ((enabled.has('gpu-util') || enabled.has('gpu-clock')) ? 1 : 0)
    + (enabled.has('gpu-temp') ? 1 : 0)
    + ((enabled.has('gpu-voltage') || enabled.has('gpu-power')) ? 1 : 0)
    + (enabled.has('gpu-fan') ? 1 : 0);
  const vramEnabled = enabled.has('gpu-mem-clock') || enabled.has('gpu-vram') || enabled.has('gpu-vram-temp');
  return {
    fps: summaryRows * ARCPOWER_ROW_HEIGHT,
    frametime: enabled.has('frametime') ? ARCPOWER_CHART_HEIGHT : 0,
    cpu: ARCPOWER_SECTION_OVERHEAD + cpuRows * ARCPOWER_ROW_HEIGHT,
    ram: enabled.has('memory-util') ? ARCPOWER_ROW_HEIGHT : 0,
    gpu: gpus * (ARCPOWER_SECTION_OVERHEAD + gpuRows * ARCPOWER_ROW_HEIGHT),
    // One single-row VRAM section per GPU (the row label carries the memory
    // source), so a secondary GPU adds exactly one row.
    vram: vramEnabled ? gpus * ARCPOWER_ROW_HEIGHT : 0,
    api: enabled.has('api') ? ARCPOWER_ROW_HEIGHT : 0,
  };
}

const REFERENCE_TOTAL_HEIGHT = (() => {
  const reference = arcpowerSectionHeights(OVERLAY_STATS_DEFAULT, 1);
  return OVERLAY_ROW_CATEGORIES.reduce((sum, category) => sum + reference[category], 0);
})();

/**
 * The ordered section layout + the window size the panel needs. The renderer
 * consumes the sections/insets; main consumes width/height.
 */
export function arcpowerLayout(input: ArcPowerLayoutInput): ArcPowerLayout {
  const heights = arcpowerSectionHeights(input.stats, input.gpuCount);
  const plan = overlayRowPlan(input.rows);
  const scale = normalizedScale(input.scale);
  const sections = OVERLAY_ROW_CATEGORIES
    .map((category, canonicalOrder) => {
      const placement = plan.placements[category];
      return {
        category,
        canonicalOrder,
        order: placement.order,
        align: placement.align,
        gap: placement.gap,
        offset: { ...placement.offset },
        height: heights[category],
        flowBottom: 0,
      };
    })
    .filter((section) => section.height > 0)
    .sort((left, right) => left.order - right.order || left.canonicalOrder - right.canonicalOrder)
    .map(({ canonicalOrder: _canonicalOrder, ...section }) => section);

  const first = sections[0];
  const padTop = first ? Math.max(0, -first.offset.y) : 0;
  let padLeft = 0;
  let padRight = 0;
  let gaps = 0;
  let total = 0;
  let flowBottom = 0;
  for (const section of sections) {
    total += section.height;
    gaps += section.gap;
    padLeft = Math.max(padLeft, -section.offset.x);
    padRight = Math.max(padRight, section.offset.x);
    section.flowBottom = Math.max(0, section.offset.y);
    flowBottom += section.flowBottom;
  }
  const delta = total - REFERENCE_TOTAL_HEIGHT;
  return {
    sections,
    padTop,
    padLeft,
    padRight,
    width: ARCPOWER_BASE_WIDTH * scale + padLeft + padRight,
    height: (ARCPOWER_BASE_HEIGHT + delta) * scale + gaps + padTop + flowBottom,
  };
}
