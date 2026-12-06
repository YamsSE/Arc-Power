import fs from 'node:fs';
import path from 'node:path';
import { OVERLAY_STOCK_ROWS } from '../shared/overlay-stock-layout.js';

const MAX_LAYOUTS = 20;
const LAYOUT_SCHEMA_VERSION = 1;
const LAYOUT_VERSION = 2;
const MAX_ROWS = 12;
const MAX_ROW_STATS = 32;
const MAX_ROW_LABEL = 24;
const POSITIONS = new Set(['top-left', 'top-right', 'bottom-left', 'bottom-right']);
const ADVANCED_POSITIONS = new Set(['left', 'right']);
const ROW_ALIGNS = new Set(['left', 'center', 'right']);
const ROW_STAT_IDS = new Set([
  'cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power', 'memory-util',
  'gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temp', 'gpu-power', 'gpu-fan',
  'gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp',
  'fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'api', 'frametime',
]);
// The historical HUD order. A v1 flat `stats` list migrates to these rows,
// so today's overlay keeps rendering exactly as before. Frametime is its own
// row directly after FPS (where the chart rendered previously).
const ROW_CATEGORIES = [
  ['fps', ['fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct']],
  ['frametime', ['frametime']],
  ['cpu', ['cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power']],
  ['ram', ['memory-util']],
  ['gpu', ['gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temp', 'gpu-power', 'gpu-fan']],
  ['vram', ['gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp']],
  ['api', ['api']],
];

function safeText(value, fallback, max = 80) {
  const text = typeof value === 'string' ? value.trim() : '';
  return text && text.length <= max ? text : fallback;
}

function safeColor(value, fallback) { return typeof value === 'string' && /^#[0-9a-f]{6}$/i.test(value) ? value : fallback; }

function isPlainObject(value) { return value !== null && typeof value === 'object' && !Array.isArray(value); }

function clamp(value, min, max) {
  const number = Number(value);
  return Number.isFinite(number) ? Math.min(max, Math.max(min, number)) : 0;
}

function rowId(value, index, used) {
  let base = typeof value === 'string' ? value.trim() : '';
  if (!base || base.length > 32) base = 'row' + index;
  base = base.replace(/[^A-Za-z0-9_-]/g, '_');
  let suffix = 2;
  let candidate = base;
  while (used.has(candidate)) {
    const tail = '-' + suffix;
    suffix += 1;
    candidate = base.slice(0, Math.max(0, 32 - tail.length)) + tail;
  }
  used.add(candidate);
  return candidate;
}

function rowStats(value, seen) {
  const stats = [];
  if (!Array.isArray(value)) return stats;
  for (const id of value) {
    if (typeof id !== 'string' || !ROW_STAT_IDS.has(id) || seen.has(id)) continue;
    if (stats.length >= MAX_ROW_STATS) break;
    seen.add(id);
    stats.push(id);
  }
  return stats;
}

function rowLabel(value) {
  if (typeof value !== 'string') return null;
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2060-\u2069\ufeff]/g, ' ')
    .replace(/[<>{}]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return null;
  return Array.from(cleaned).slice(0, MAX_ROW_LABEL).join('');
}

function normalizeRow(raw, index, used, seen) {
  const offset = isPlainObject(raw.offset) ? raw.offset : null;
  const row = {
    id: rowId(raw.id, index, used),
    stats: rowStats(raw.stats, seen),
    align: ROW_ALIGNS.has(raw.align) ? raw.align : 'left',
    gap: clamp(raw.gap, 0, 64),
    offset: {
      x: offset ? clamp(offset.x, -2048, 2048) : 0,
      y: offset ? clamp(offset.y, -2048, 2048) : 0,
    },
  };
  const label = rowLabel(raw.label);
  if (label !== null) row.label = label;
  return row;
}

function migrateRows(source) {
  const flat = Array.isArray(source)
    ? [...new Set(source.filter((id) => typeof id === 'string' && ROW_STAT_IDS.has(id)).slice(0, 64))]
    : [];
  const present = new Set(flat);
  const rows = [];
  for (const [id, stats] of ROW_CATEGORIES) {
    const selected = stats.filter((stat) => present.has(stat));
    if (selected.length) rows.push({ id, stats: selected, align: 'left', gap: 0, offset: { x: 0, y: 0 } });
  }
  return rows;
}

function normalizeRows(raw, fallback) {
  if (!Array.isArray(raw.rows)) {
    // A legacy layout with flat stats migrates those stats. A layout with
    // neither rows nor stats is the stock plan (fresh install / empty sidecar),
    // not the legacy settings-stat default.
    if (Array.isArray(raw.stats)) return migrateRows(raw.stats);
    return OVERLAY_STOCK_ROWS.map((row) => ({
      ...row,
      stats: [...row.stats],
      offset: { ...row.offset },
    }));
  }
  const used = new Set();
  const seen = new Set();
  const rows = [];
  for (let index = 0; index < raw.rows.length && rows.length < MAX_ROWS; index += 1) {
    const item = raw.rows[index];
    if (!isPlainObject(item)) continue;
    rows.push(normalizeRow(item, index + 1, used, seen));
  }
  // A non-empty rows array whose entries are all unusable must not erase the
  // layout: migrate the flat stats instead. An explicit empty array stays
  // empty (it is a deliberate "no rows" document).
  if (rows.length === 0 && raw.rows.length > 0) return migrateRows(raw.stats ?? fallback.stats);
  return splitFrametime(rows);
}

// Frametime used to live inside the FPS row. Split it into its own last row
// so the chart can be reordered/removed like any other section.
function splitFrametime(rows) {
  if (!rows.some((row) => row.stats.includes('frametime') && row.stats.length > 1)) return rows;
  const cleaned = [];
  let insertAt = -1;
  for (const row of rows) {
    if (row.stats.includes('frametime') && insertAt < 0) insertAt = cleaned.length;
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

function mirrorStats(rows) {
  const seen = new Set();
  const stats = [];
  for (const row of rows) {
    for (const id of row.stats) {
      if (seen.has(id)) continue;
      seen.add(id);
      stats.push(id);
    }
  }
  return stats;
}

export function normalizeOverlayLayout(raw = {}, fallback = {}) {
  const id = safeText(raw.id, safeText(fallback.id, 'default'), 96).replace(/[^A-Za-z0-9_-]/g, '_');
  const name = safeText(raw.name, safeText(fallback.name, 'Default'), 64);
  const rows = normalizeRows(raw, fallback);
  const deviceKeys = Array.isArray(raw.deviceKeys ?? fallback.deviceKeys) ? [...new Set((raw.deviceKeys ?? fallback.deviceKeys).filter((key) => typeof key === 'string' && key.length <= 256).slice(0, 64))] : null;
  return {
    id, name,
    layoutVersion: LAYOUT_VERSION,
    position: POSITIONS.has(raw.position) ? raw.position : (POSITIONS.has(fallback.position) ? fallback.position : 'top-left'),
    scale: Math.min(2, Math.max(.5, Number.isFinite(Number(raw.scale ?? fallback.scale)) ? Number(raw.scale ?? fallback.scale) : 1)),
    // Classic is the stock theme. A stored 'arc' is ignored at read time (no
    // rewrite) so both hosts resolve the same classic presentation.
    theme: 'classic',
    stats: mirrorStats(rows),
    rows,
    deviceKeys,
    background: {
      enabled: raw.background?.enabled === true || (raw.background === undefined && fallback.background?.enabled === true),
      color: safeColor(raw.background?.color ?? fallback.background?.color, '#000000'),
      opacity: Math.min(1, Math.max(0, Number(raw.background?.opacity ?? fallback.background?.opacity ?? .5))),
    },
    advancedPosition: ADVANCED_POSITIONS.has(raw.advancedPosition) ? raw.advancedPosition : (ADVANCED_POSITIONS.has(fallback.advancedPosition) ? fallback.advancedPosition : 'right'),
  };
}

export class OverlayLayoutStore {
  constructor({ dir, defaults = {} } = {}) {
    this.filePath = path.join(dir, 'overlay-layouts.json');
    this.defaults = defaults;
  }

  _defaults() { return typeof this.defaults === 'function' ? this.defaults() : this.defaults; }

  _read() {
    if (!fs.existsSync(this.filePath)) return { schemaVersion: LAYOUT_SCHEMA_VERSION, activeId: 'default', layouts: [normalizeOverlayLayout({ id: 'default', name: 'Default' }, this._defaults())] };
    const raw = JSON.parse(fs.readFileSync(this.filePath, 'utf8').replace(/^\uFEFF/, ''));
    if (raw?.schemaVersion > LAYOUT_SCHEMA_VERSION) throw new Error('overlay-layouts.json was created by a newer Arc Power version');
    const defaults = this._defaults();
    const layouts = Array.isArray(raw?.layouts) ? raw.layouts.map((item) => normalizeOverlayLayout(item, defaults)).slice(0, MAX_LAYOUTS) : [];
    const safe = layouts.length ? layouts : [normalizeOverlayLayout({ id: 'default', name: 'Default' }, defaults)];
    const activeId = safe.some((item) => item.id === raw?.activeId) ? raw.activeId : safe[0].id;
    return { schemaVersion: LAYOUT_SCHEMA_VERSION, activeId, layouts: safe };
  }

  _write(data) {
    fs.mkdirSync(path.dirname(this.filePath), { recursive: true });
    const tmp = `${this.filePath}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(data, null, 2));
    fs.renameSync(tmp, this.filePath);
  }

  load() { return this._read(); }
  save(layout) {
    const data = this._read();
    const normalized = normalizeOverlayLayout(layout, this._defaults());
    const layouts = [...data.layouts.filter((item) => item.id !== normalized.id), normalized].slice(0, MAX_LAYOUTS);
    this._write({ ...data, layouts });
    return { ...data, layouts };
  }
  rename(id, name) {
    const data = this._read();
    const target = data.layouts.find((item) => item.id === id);
    if (!target) throw new Error('Overlay layout not found');
    target.name = safeText(name, target.name, 64);
    this._write(data);
    return data;
  }
  select(id) {
    const data = this._read();
    if (!data.layouts.some((item) => item.id === id)) throw new Error('Overlay layout not found');
    data.activeId = id;
    this._write(data);
    return data;
  }
  delete(id) {
    const data = this._read();
    if (data.layouts.length <= 1) throw new Error('The default overlay layout cannot be deleted');
    data.layouts = data.layouts.filter((item) => item.id !== id);
    if (!data.layouts.some((item) => item.id === data.activeId)) data.activeId = data.layouts[0].id;
    this._write(data);
    return data;
  }
}

export { MAX_LAYOUTS, LAYOUT_SCHEMA_VERSION, LAYOUT_VERSION };
