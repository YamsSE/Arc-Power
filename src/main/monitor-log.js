// Arc Power - M4-D2 Monitoring log-to-file writer (electron-free).
//
// Appends one READABLE, ALIGNED line per telemetry sample to
//   <Documents>\Arc Power\monitor-YYYYMMDD.txt
// The line format is fixed-width monospace columns (right-aligned, ' | '
// separators, a '-' for null values) with a ONE-TIME header row per file
// (all 22 fields). The timestamp derives from sample.t (epoch SECONDS -
// the real telemetry's timeStamp) via Date(t*1000), formatted locally as
// "YYYY-MM-DD HH:MM:SS". IO errors are reported as { ok: false, error } -
// the app NEVER crashes on a log write. The env knob RID_MOCK_LOG_DIR
// redirects the directory (ui-verify writes to a temp dir instead of the
// real Documents).

import fs from 'node:fs';
import path from 'node:path';

// M4J (E): the 22 columns - key + fixed display width. The header is the
// column NAMES right-aligned to the same widths (the header + the data
// lines align in a monospace viewer). M4M (C): the VRAM-used column reads
// decimal GB ('gpuMemUsedGb', width 12 so the 12-char header still fits
// its column) - the payload key stays gpuMemUsedBytes (ipc-core/sys-stats);
// formatLogLine special-cases the cell.
const COLUMNS = [
  { key: 'timestamp', width: 19 }, // 'YYYY-MM-DD HH:MM:SS'
  { key: 'gpuClockMhz', width: 11 },
  { key: 'memClockMhz', width: 11 },
  { key: 'tempC', width: 5 },
  { key: 'powerW', width: 6 },
  { key: 'utilPct', width: 7 },
  { key: 'fanRpm', width: 6 },
  { key: 'cpuUtilPct', width: 10 },
  { key: 'cpuTempC', width: 8 },
  { key: 'cpuFreqMhz', width: 10 },
  { key: 'gpuMemUsedGb', width: 12 },
  { key: 'fps', width: 3 },
  { key: 'gpuVoltageV', width: 11 },
  { key: 'vramTempC', width: 9 },
  { key: 'cpuPowerW', width: 9 },
  { key: 'memoryUsedGb', width: 13 },
  { key: 'memoryCapacityGb', width: 16 },
  { key: 'frameTimeMs', width: 11 },
  { key: 'avgFps', width: 7 },
  { key: 'low1Pct', width: 7 },
  { key: 'low01Pct', width: 8 },
  { key: 'p99', width: 5 },
];

export const MONITOR_LOG_HEADER = COLUMNS.map((c) => c.key.padStart(c.width)).join(' | ');

const SEPARATOR = ' | ';

/** Format one epoch-seconds timestamp as local "YYYY-MM-DD HH:MM:SS". */
function formatTimestamp(epochSeconds) {
  if (typeof epochSeconds !== 'number' || !Number.isFinite(epochSeconds)) return null;
  const d = new Date(epochSeconds * 1000);
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** One cell: '-' for null/undefined, right-aligned to the column width. */
function formatCell(value, width) {
  let text;
  if (value === null || value === undefined) {
    text = '-';
  } else if (Array.isArray(value)) {
    text = value.length > 0 ? value.join(';') : '-';
  } else if (typeof value === 'number' && Number.isFinite(value) && !Number.isInteger(value)) {
    // M4J final-review nit: a float column must never overflow its width
    // (mock power floats like 38.79999999993015 break the column
    // alignment) - one decimal for the float columns.
    text = String(Number(value.toFixed(1)));
  } else {
    text = String(value);
  }
  return text.length >= width ? text : text.padStart(width);
}

/**
 * M4M (C): bytes -> decimal GB with ONE decimal, returned as a STRING
 * ('3.0' - a NUMBER would route through formatCell's float branch and lose
 * the trailing .0). Null/undefined -> null (the '-' cell).
 */
function formatGb(bytes) {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes)) return null;
  return (bytes / 1e9).toFixed(1);
}

/**
 * @param {object} sample the full telemetry sample (the pushed fields +
 *   the 4 system-stats fields + fps)
 * @returns {string} one aligned line (no trailing newline)
 */
export function formatLogLine(sample) {
  const cells = COLUMNS.map((c) => {
    if (c.key === 'timestamp') {
      const ts = formatTimestamp(sample.t);
      return ts === null ? '-'.padStart(c.width) : ts.padStart(c.width);
    }
    // M4M (C): the renamed cell formats the BYTES sample directly - a naive
    // sample[c.key] read ('gpuMemUsedGb') would produce 12 cells of '-' (the
    // payload key stays gpuMemUsedBytes).
    if (c.key === 'gpuMemUsedGb') {
      const gb = formatGb(sample.gpuMemUsedBytes);
      return gb === null ? '-'.padStart(c.width) : gb.padStart(c.width);
    }
    if (c.key === 'memoryUsedGb') {
      const gb = formatGb(sample.memoryUsedBytes);
      return gb === null ? '-'.padStart(c.width) : gb.padStart(c.width);
    }
    if (c.key === 'memoryCapacityGb') {
      const gb = formatGb(sample.memoryCapacityBytes);
      return gb === null ? '-'.padStart(c.width) : gb.padStart(c.width);
    }
    return formatCell(sample[c.key], c.width);
  });
  return cells.join(SEPARATOR);
}

/**
 * Day-files kept for the Monitoring log. Only `monitor-YYYYMMDD.txt` files
 * are candidates; anything else in the log directory is untouched.
 */
export const MONITOR_LOG_RETENTION_DAYS = 14;
const FLUSH_INTERVAL_MS = 1000;
const MAX_PENDING_BYTES = 4 * 1024 * 1024;

function dayFileName(date) {
  const yyyymmdd = `${date.getFullYear()}${String(date.getMonth() + 1).padStart(2, '0')}${String(date.getDate()).padStart(2, '0')}`;
  return `monitor-${yyyymmdd}.txt`;
}

/** Delete day-files older than the retention window (best effort). */
function pruneExpiredDayFiles(dir, date) {
  let names;
  try { names = fs.readdirSync(dir); } catch { return; }
  const cutoff = Date.UTC(date.getFullYear(), date.getMonth(), date.getDate())
    - (MONITOR_LOG_RETENTION_DAYS - 1) * 86400000;
  for (const name of names) {
    const match = /^monitor-(\d{4})(\d{2})(\d{2})\.txt$/.exec(name);
    if (!match) continue;
    const month = Number(match[2]);
    const day = Number(match[3]);
    if (month < 1 || month > 12 || day < 1 || day > 31) continue;
    if (Date.UTC(Number(match[1]), month - 1, day) >= cutoff) continue;
    const file = path.join(dir, name);
    try {
      if (fs.statSync(file).isFile()) fs.rmSync(file, { force: true });
    } catch { /* retention is best effort; retried on the next open */ }
  }
}

/**
 * The writer: one open handle per day-file, sample lines buffered in memory
 * and flushed on an interval (plus on close). The header is written when the
 * file opens; a file removed under us is recreated with its header on the
 * next flush. Never throws - every IO failure degrades to { ok: false }.
 * @param {{
 *   dir?: string,          // explicit test dep wins over everything
 *   getLogDir?: () => string|null|undefined, // persisted monitorLogDir (host-resolved; below env) 
 *   getDocumentsDir?: () => string,  // injectable (tests/electron)
 *   now?: () => Date,      // injectable clock
 *   flushIntervalMs?: number, // default 1000; 0 disables the timer (tests)
 * }} [deps]
 */
export function createMonitorLog(deps = {}) {
  const getDocumentsDir = deps.getDocumentsDir ?? (() => {
    throw new Error('no documents dir provider');
  });
  const dir = deps.dir ?? null; // explicit dir wins (tests)
  const getLogDir = typeof deps.getLogDir === 'function' ? deps.getLogDir : null;
  const now = deps.now ?? (() => new Date());
  const flushIntervalMs = deps.flushIntervalMs ?? FLUSH_INTERVAL_MS;
  let current = null; // { path, fd }
  let pending = '';
  let timer = null;

  const resolveDir = () => {
    if (dir) return dir;
    const envDir = process.env.RID_MOCK_LOG_DIR;
    if (envDir) return envDir;
    const configured = getLogDir ? getLogDir() : undefined;
    if (typeof configured === 'string' && configured) return configured;
    return path.join(getDocumentsDir(), 'Arc Power');
  };

  const closeCurrent = () => {
    if (current) {
      try { fs.closeSync(current.fd); } catch { /* already closed */ }
      current = null;
    }
  };

  const openFile = (file, date) => {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    const fd = fs.openSync(file, 'a');
    current = { path: file, fd };
    // M10b: the header must exist on every file this process opens, even a
    // pre-existing one (an app restart same day keeps the one-header-per-
    // process contract the log viewer expects).
    fs.writeSync(fd, MONITOR_LOG_HEADER + '\n');
    pruneExpiredDayFiles(path.dirname(file), date);
  };

  const ensureTimer = () => {
    if (timer || flushIntervalMs <= 0) return;
    timer = setInterval(() => { flush(); }, flushIntervalMs);
    // Do not keep the process alive just for the flush timer.
    timer.unref?.();
  };

  /** Write the buffered lines. M10b: recreate a removed file with its header. */
  const flush = () => {
    if (pending.length === 0) return { ok: true };
    try {
      if (!current) throw new Error('monitor log is not open');
      if (!fs.existsSync(current.path)) {
        const file = current.path;
        closeCurrent();
        openFile(file, now());
      }
      fs.writeSync(current.fd, pending);
      pending = '';
      return { ok: true, file: current.path };
    } catch (err) {
      if (pending.length > MAX_PENDING_BYTES) pending = '';
      return { ok: false, error: err.message };
    }
  };

  return {
    /**
     * Queue one sample line. { ok: false, error } on IO failure - never
     * throws.
     * @param {object} sample
     * @returns {Promise<{ ok: boolean, error?: string, file?: string }>}
     */
    async append(sample) {
      try {
        const date = now();
        const file = path.join(resolveDir(), dayFileName(date));
        if (current && current.path !== file) {
          const flushed = flush();
          if (!flushed.ok) return flushed;
          closeCurrent();
        }
        if (!current) {
          openFile(file, date);
          ensureTimer();
        }
        pending += formatLogLine(sample) + '\n';
        return { ok: true, file };
      } catch (err) {
        return { ok: false, error: err.message };
      }
    },
    /** Flush buffered lines without closing the day-file. */
    flush,
    /** Effective log directory (explicit > env > getLogDir > Documents). */
    resolveDir,
    /** Flush and close; the app calls this from its quit path. */
    close() {
      if (timer) { clearInterval(timer); timer = null; }
      const result = flush();
      closeCurrent();
      return result;
    },
  };
}
