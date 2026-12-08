// Arc Power Overlay window sizing - the Electron main mirror of
// src/renderer/pure/overlay-sizing.ts.
//
// WARNING: keep this file in lockstep with the renderer module. The renderer
// decides where the sections land (the first section's negative-offset top
// padding and each positive Y offset's flow reservation); this module decides
// how large the BrowserWindow must be. A drift clips the HUD.
// test/overlay-sizing.test.ts compares both implementations on every fixture.

export const ARCPOWER_BASE_WIDTH = 336;
export const ARCPOWER_BASE_HEIGHT = 426;
export const ARCPOWER_ROW_HEIGHT = 21;
export const ARCPOWER_SECTION_OVERHEAD = 24;
export const ARCPOWER_CHART_HEIGHT=38;

const ROW_CATEGORIES = ['fps', 'frametime', 'cpu', 'ram', 'gpu', 'vram', 'api'];
const SUMMARY_STATS = ['fps-avg', 'fps-1pct-low', 'fps-01pct-low', 'fps-99pct', 'fps'];
const STAT_CATEGORY = {
  'fps': 'fps', 'fps-avg': 'fps', 'fps-01pct-low': 'fps', 'fps-1pct-low': 'fps', 'fps-99pct': 'fps', frametime: 'frametime',
  'cpu-util': 'cpu', 'cpu-clock': 'cpu', 'cpu-temp': 'cpu', 'cpu-power': 'cpu',
  'memory-util': 'ram',
  'gpu-util': 'gpu', 'gpu-clock': 'gpu', 'gpu-voltage': 'gpu', 'gpu-temp': 'gpu', 'gpu-power': 'gpu', 'gpu-fan': 'gpu',
  'gpu-mem-clock': 'vram', 'gpu-vram': 'vram', 'gpu-vram-temp': 'vram',
  api: 'api',
};
const DEFAULT_STATS = [
  'cpu-util', 'cpu-temp', 'cpu-power',
  'memory-util',
  'gpu-util', 'gpu-temp', 'gpu-power', 'gpu-vram',
  'fps', 'api', 'frametime',
];

function categoryOfStat(stat) {
  return typeof stat === 'string' ? STAT_CATEGORY[stat] ?? null : null;
}

function normalizeStats(stats) {
  if (!Array.isArray(stats)) return [...DEFAULT_STATS];
  const seen = new Set();
  const out = [];
  for (const id of stats) {
    if (typeof id === 'string' && STAT_CATEGORY[id] && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  return out;
}

function rowPlan(rows) {
  const canonical = Object.fromEntries(ROW_CATEGORIES.map((category, index) => [category, {
    order: index, align: 'left', gap: 0, offset: { x: 0, y: 0 },
  }]));
  if (!Array.isArray(rows) || rows.length === 0) {
    return { active: false, placements: canonical };
  }
  const placements = { ...canonical };
  const claimed = new Set();
  let order = 0;
  for (const row of rows.slice(0, 12)) {
    if (!row || typeof row !== 'object' || !Array.isArray(row.stats)) continue;
    const categories = [];
    for (const stat of row.stats) {
      const category = categoryOfStat(stat);
      if (category && !claimed.has(category) && !categories.includes(category)) categories.push(category);
    }
    if (categories.length === 0) continue;
    const align = row.align === 'center' || row.align === 'right' ? row.align : 'left';
    const gap = typeof row.gap === 'number' && Number.isFinite(row.gap) ? Math.min(64, Math.max(0, row.gap)) : 0;
    const offset = row.offset && typeof row.offset === 'object' && !Array.isArray(row.offset) ? row.offset : {};
    const x = typeof offset.x === 'number' && Number.isFinite(offset.x) ? Math.min(2048, Math.max(-2048, offset.x)) : 0;
    const y = typeof offset.y === 'number' && Number.isFinite(offset.y) ? Math.min(2048, Math.max(-2048, offset.y)) : 0;
    categories.forEach((category, index) => {
      claimed.add(category);
      placements[category] = {
        order,
        align,
        gap: index === 0 ? gap : 0,
        offset: { x, y },
      };
    });
    order += 1;
  }
  let fallback = order;
  for (const category of ROW_CATEGORIES) {
    if (!claimed.has(category)) {
      placements[category] = { order: fallback, align: 'left', gap: 0, offset: { x: 0, y: 0 } };
      fallback += 1;
    }
  }
  return { active: true, placements };
}

function normalizedGpuCount(value) {
  if (!Number.isFinite(value)) return 1;
  return Math.max(1, Math.min(32, Math.floor(value)));
}

function normalizedScale(value) {
  if (!Number.isFinite(value) || value <= 0) return 1;
  return Math.min(2, Math.max(0.5, value));
}

export function arcpowerSectionHeights(stats, gpuCount) {
  const enabled = new Set(normalizeStats(stats));
  const gpus = normalizedGpuCount(gpuCount);
  const summaryRows = SUMMARY_STATS.filter((id) => enabled.has(id)).length;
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
    vram: vramEnabled ? gpus * ARCPOWER_ROW_HEIGHT : 0,
    api: enabled.has('api') ? ARCPOWER_ROW_HEIGHT : 0,
  };
}

const REFERENCE_TOTAL_HEIGHT = (() => {
  const reference = arcpowerSectionHeights(DEFAULT_STATS, 1);
  return ROW_CATEGORIES.reduce((sum, category) => sum + reference[category], 0);
})();

export function arcpowerLayout(input) {
  const heights = arcpowerSectionHeights(input.stats, input.gpuCount);
  const plan = rowPlan(input.rows);
  const scale = normalizedScale(input.scale);
  const sections = ROW_CATEGORIES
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
