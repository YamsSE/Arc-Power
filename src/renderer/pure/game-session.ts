// Per-game session summaries (Phase 3B).
//
// The native host records one summary per completed game session in
// game-sessions.json; the mock/unelevated Electron broker serves the same
// read-only channels from that sidecar. This module owns the DOM-free
// formatting shared by the Dashboard and Profiles and never throws on a
// malformed or partial row.
//
// A session row persists the catalog path, never a display name or artwork.
// The catalog is the single source of truth for both, so the join lives here
// (catalogEntryForPath / resolveSessionGame) and the UI only falls back to the
// executable name when there is no catalog entry at all.

import type { GameCatalogEntry } from '../types.ts';

export interface GameSessionMetric {
  count: number;
  min: number | null;
  mean: number | null;
  max: number | null;
}

export interface GameSession {
  id: string;
  catalogPath: string;
  endMs: number;
  /** Process lifetime for new rows; focused time for rows written before
   *  process-lifetime duration existed (those have no focusMs). */
  durationMs: number;
  /** Foreground time inside durationMs. Absent on legacy rows. */
  focusMs?: number | null;
  fpsSampleCount: number;
  sampledMeanFps: number | null;
  deviceKey?: string | null;
  sampledMinFps?: number | null;
  sampledMaxFps?: number | null;
  sampledLow1Pct?: number | null;
  gpuTempC: GameSessionMetric;
  powerW: GameSessionMetric;
  gpuUtilPct: GameSessionMetric;
  vramPeakBytes?: number | null;
  vramTotalBytes?: number | null;
}

export interface GameSessionSummary {
  duration: string;
  /** True when the row predates process-lifetime duration: durationMs is
   *  then focused time, so the UI must not label it as the whole session. */
  durationIsFocusOnly: boolean;
  /** Focused time inside the session, or null when the row has no focusMs. */
  focus: string | null;
  fps: string;
  low: string | null;
  temperature: string;
  power: string;
  vram: string;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** Floor to whole seconds; omit a zero second field at minute scale. */
export function formatSessionDuration(ms: number): string {
  const value = finiteNumber(ms);
  if (value === null || value <= 0) return '0s';
  const totalSeconds = Math.floor(value / 1000);
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (seconds === 0) return `${minutes}m`;
  return `${minutes}m ${String(seconds).padStart(2, '0')}s`;
}

export function sessionMetricText(
  metric: GameSessionMetric | null | undefined,
  unit: string,
  digits = 1,
): string {
  const count = finiteNumber(metric?.count);
  const mean = finiteNumber(metric?.mean);
  if (count === null || count <= 0 || mean === null) return '—';
  const requested = finiteNumber(digits);
  const precision = Math.max(0, Math.min(6, Math.trunc(requested ?? 0)));
  const text = mean.toFixed(precision);
  return unit ? `${text} ${unit} avg` : `${text} avg`;
}

function formatVram(peakBytes: number | null, totalBytes: number | null): string {
  if (peakBytes === null) return '—';
  const peakGb = (peakBytes / (1024 ** 3)).toFixed(1);
  if (totalBytes === null || totalBytes <= 0) return `${peakGb} GB peak`;
  return `${peakGb} / ${(totalBytes / (1024 ** 3)).toFixed(1)} GB`;
}

export function formatSessionSummary(session: GameSession | null | undefined): GameSessionSummary {
  const duration = formatSessionDuration(finiteNumber(session?.durationMs) ?? 0);
  const focusMs = finiteNumber(session?.focusMs);
  const mean = finiteNumber(session?.sampledMeanFps);
  const min = finiteNumber(session?.sampledMinFps);
  const max = finiteNumber(session?.sampledMaxFps);
  let fps = '—';
  if (mean !== null) {
    fps = `${Math.round(mean)} avg`;
    if (min !== null && max !== null) fps += ` · ${Math.round(min)}–${Math.round(max)}`;
  }
  const lowValue = finiteNumber(session?.sampledLow1Pct);
  return {
    duration,
    durationIsFocusOnly: focusMs === null,
    focus: focusMs === null ? null : formatSessionDuration(focusMs),
    fps,
    low: lowValue === null ? null : `${Math.round(lowValue)} 1%`,
    temperature: sessionMetricText(session?.gpuTempC, '°C', 1),
    power: sessionMetricText(session?.powerW, 'W', 1),
    vram: formatVram(finiteNumber(session?.vramPeakBytes), finiteNumber(session?.vramTotalBytes)),
  };
}

/** Case-insensitive Windows path key (the catalog and the session store
 *  already agree on separators; this keeps a trailing slash from missing). */
export function normalizeSessionPath(value: unknown): string {
  if (typeof value !== 'string') return '';
  return value.replace(/\//g, '\\').trim().replace(/[\\/ ]+$/, '').toLowerCase();
}

/** The session store keeps the executable path only; this is the fallback
 *  label shown when the catalog has no matching entry. */
export function sessionExeName(catalogPath: string | null | undefined): string {
  const trimmed = typeof catalogPath === 'string' ? catalogPath.replace(/[\\/]+$/, '') : '';
  const name = trimmed.split(/[\\/]/).pop();
  return name && name.length > 0 ? name : 'Unknown game';
}

/** Exact (case-insensitive) catalog lookup by executable path. */
export function catalogEntryForPath(
  catalog: GameCatalogEntry[] | null | undefined,
  exePath: string | null | undefined,
): GameCatalogEntry | null {
  if (!Array.isArray(catalog)) return null;
  const target = normalizeSessionPath(exePath);
  if (!target) return null;
  for (const entry of catalog) {
    if (!entry || typeof entry !== 'object') continue;
    if (normalizeSessionPath(entry.exePath) === target) return entry;
  }
  return null;
}

export interface SessionGameIdentity {
  /** Catalog display name, or the executable name when uncatalogued. */
  displayName: string;
  /** False means the name is the executable fallback, not a catalog name. */
  catalogued: boolean;
  /** Always the executable file name, shown as the secondary identifier. */
  exeName: string;
  artwork: string | null;
  banner: string | null;
}

export function resolveSessionGame(
  session: GameSession | null | undefined,
  catalog: GameCatalogEntry[] | null | undefined,
): SessionGameIdentity {
  const exeName = sessionExeName(session?.catalogPath);
  const entry = catalogEntryForPath(catalog, session?.catalogPath);
  if (!entry) {
    return { displayName: exeName, catalogued: false, exeName, artwork: null, banner: null };
  }
  const name = typeof entry.displayName === 'string' ? entry.displayName.trim() : '';
  return {
    displayName: name.length > 0 ? name : exeName,
    catalogued: true,
    exeName,
    artwork: typeof entry.artwork === 'string' && entry.artwork.length > 0 ? entry.artwork : null,
    banner: typeof entry.banner === 'string' && entry.banner.length > 0 ? entry.banner : null,
  };
}

/**
 * A session can end without a single verified FPS sample (RTSS never attached
 * to that game, or the game never presented while in focus). That would make
 * the card's headline FPS read "not captured" even though the same game has a
 * measured record nearby. When that happens, use the same game's newest
 * measured record inside a short tail window; any other case stays strictly
 * newest-by-end-time.
 */
export const LAST_SESSION_FPS_TAIL_WINDOW_MS = 5 * 60 * 1000;

export function selectLastSession(list: GameSession[] | null | undefined): GameSession | null {
  const newest = newestSession(list);
  if (!newest || finiteNumber(newest.sampledMeanFps) !== null) return newest;
  const newestEnd = finiteNumber(newest.endMs) ?? 0;
  const newestPath = normalizeSessionPath(newest.catalogPath);
  let measured: GameSession | null = null;
  let measuredEnd = Number.NEGATIVE_INFINITY;
  for (const session of list ?? []) {
    if (!session || typeof session !== 'object') continue;
    if (normalizeSessionPath(session.catalogPath) !== newestPath) continue;
    if (finiteNumber(session.sampledMeanFps) === null) continue;
    const end = finiteNumber(session.endMs);
    if (end === null || end > newestEnd || newestEnd - end > LAST_SESSION_FPS_TAIL_WINDOW_MS) continue;
    if (end > measuredEnd) {
      measured = session;
      measuredEnd = end;
    }
  }
  return measured ?? newest;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/** Compact local end time: "Today 18:32", "Yesterday 18:32", "Dec 3, 18:32". */
export function formatSessionEnded(endMs: number | null | undefined, nowMs = Date.now()): string {
  const end = finiteNumber(endMs);
  if (end === null || end <= 0) return '';
  const ended = new Date(end);
  const now = new Date(finiteNumber(nowMs) ?? Date.now());
  const startOfDay = (date: Date): number => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const dayDelta = Math.round((startOfDay(now) - startOfDay(ended)) / 86_400_000);
  const time = `${String(ended.getHours()).padStart(2, '0')}:${String(ended.getMinutes()).padStart(2, '0')}`;
  if (dayDelta === 0) return `Today ${time}`;
  if (dayDelta === 1) return `Yesterday ${time}`;
  return `${MONTHS[ended.getMonth()]} ${ended.getDate()}, ${time}`;
}

/** Case-insensitive Windows-path lookup against the latest-by-path map. */
export function latestSessionForPath(
  latest: Record<string, GameSession> | null | undefined,
  exePath: string | null | undefined,
): GameSession | null {
  if (!latest || typeof latest !== 'object') return null;
  const target = normalizeSessionPath(exePath);
  if (!target) return null;
  let best: GameSession | null = null;
  for (const [key, session] of Object.entries(latest)) {
    if (!session || typeof session !== 'object') continue;
    const catalogPath = typeof session.catalogPath === 'string' ? session.catalogPath : key;
    if (normalizeSessionPath(key) !== target && normalizeSessionPath(catalogPath) !== target) continue;
    if (!best || (finiteNumber(session.endMs) ?? 0) > (finiteNumber(best.endMs) ?? 0)) best = session;
  }
  return best;
}

/** Compact one-line catalog hint, or null when the game has no session. */
export function sessionCatalogLine(session: GameSession | null | undefined): string | null {
  if (!session) return null;
  const duration = formatSessionDuration(finiteNumber(session.durationMs) ?? 0);
  const mean = finiteNumber(session.sampledMeanFps);
  return mean === null ? `Last: ${duration}` : `Last: ${duration} · ${Math.round(mean)} avg`;
}

export function newestSession(list: GameSession[] | null | undefined): GameSession | null {
  if (!Array.isArray(list)) return null;
  let newest: GameSession | null = null;
  let newestEnd = Number.NEGATIVE_INFINITY;
  for (const session of list) {
    if (!session || typeof session !== 'object') continue;
    const end = finiteNumber(session.endMs);
    if (end === null) continue;
    if (newest === null || end > newestEnd) {
      newest = session;
      newestEnd = end;
    }
  }
  return newest;
}
