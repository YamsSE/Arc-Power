// Per-game session summaries (Phase 3B).
//
// The native host records one summary per completed game session in
// game-sessions.json; the mock/unelevated Electron broker serves the same
// read-only channels from that sidecar. This module owns the DOM-free
// formatting shared by Monitoring and Profiles and never throws on a
// malformed or partial row.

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
  durationMs: number;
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
    fps,
    low: lowValue === null ? null : `${Math.round(lowValue)} 1%`,
    temperature: sessionMetricText(session?.gpuTempC, '°C', 1),
    power: sessionMetricText(session?.powerW, 'W', 1),
    vram: formatVram(finiteNumber(session?.vramPeakBytes), finiteNumber(session?.vramTotalBytes)),
  };
}

function normalizeSessionPath(value: unknown): string {
  if (typeof value !== 'string') return '';
  return value.replace(/\//g, '\\').trim().replace(/[ ]+$/, '').toLowerCase();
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
