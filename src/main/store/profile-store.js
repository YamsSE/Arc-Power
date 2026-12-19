// Arc Power - M1 ProfileStore: profiles.json + settings.json at
// %APPDATA%\ArcPower, schemaVersion'd, migrated on load, written
// atomically (temp file + rename) so a crash mid-write can never corrupt
// the real file. Unknown/newer schema versions are refused with a clear
// error - never clobbered.

import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { isDeepStrictEqual } from 'node:util';
import { migrateStoreData, SCHEMA_VERSION } from './migrations.js';
import { TELEMETRY_POLL_MS_DEFAULT } from '../telemetry/constants.js';
import { isValidProfileId } from './profile-identity.js';

// 1.0.1 Themes: the canonical theme ids - the persisted-truth owner of the
// list. The renderer mirror lives in src/renderer/pure/theme.ts and the
// envelope-validation mirror in src/main/ipc-core.js (keep the three in
// lockstep). Arc Classic is the stock theme: absent on old settings files
// -> 'classic'; a garbage value degrades to 'classic' at the STORE (the
// channel keeps the current theme - never a silent reset).
// keep in sync with DEFAULT_THEME (pure/theme.ts); enforced by test/theme-mirror.test.js
const THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];

const ARC_SLEEP_DEFAULTS = Object.freeze({
  idleEnabled: false,
  adaptiveEnabled: false,
  idleAfterSeconds: 300,
  idleFps: 30,
  adaptiveMinFps: 60,
  adaptiveMaxFps: 144,
  adaptiveTargetLoadPct: 85,
});

function boundedInteger(value, fallback, min, max) {
  const number = Number(value);
  return Number.isFinite(number) ? Math.max(min, Math.min(max, Math.round(number))) : fallback;
}

function normalizeArcSleepSettings(value) {
  const input = value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  const min = boundedInteger(input.adaptiveMinFps, ARC_SLEEP_DEFAULTS.adaptiveMinFps, 30, 1000);
  const max = boundedInteger(input.adaptiveMaxFps, ARC_SLEEP_DEFAULTS.adaptiveMaxFps, 30, 1000);
  return {
    idleEnabled: input.idleEnabled === true,
    adaptiveEnabled: input.adaptiveEnabled === true,
    idleAfterSeconds: boundedInteger(input.idleAfterSeconds, ARC_SLEEP_DEFAULTS.idleAfterSeconds, 60, 3600),
    idleFps: boundedInteger(input.idleFps, ARC_SLEEP_DEFAULTS.idleFps, 15, 120),
    adaptiveMinFps: min >= max ? ARC_SLEEP_DEFAULTS.adaptiveMinFps : min,
    adaptiveMaxFps: min >= max ? ARC_SLEEP_DEFAULTS.adaptiveMaxFps : max,
    adaptiveTargetLoadPct: boundedInteger(input.adaptiveTargetLoadPct, ARC_SLEEP_DEFAULTS.adaptiveTargetLoadPct, 50, 99),
  };
}

function normalizeArcSleepFrameLimitBase(value) {
  if (value === null) return null;
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  return { enabled: value.enabled === true, value: boundedInteger(value.value, 60, 1, 1000) };
}

function normalizeArcSleepJournal(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  try {
    const serialized = JSON.stringify(value);
    return serialized === undefined ? null : JSON.parse(serialized);
  } catch {
    return null;
  }
}

function normalizeArcSleepPendingExpected(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)
    || !Number.isInteger(value.limit) || value.limit < 0 || value.limit > 0xFFFFFFFF
    || !Number.isInteger(value.denominator) || value.denominator < 0 || value.denominator > 0xFFFFFFFF
    || typeof value.limiterEnabled !== 'boolean') return null;
  return { limit: value.limit, denominator: value.denominator, limiterEnabled: value.limiterEnabled };
}

// M5: the canonical overlay corner ids - the persisted-truth owner of the
// list (the THEMES pattern). The renderer mirror lives in
// src/renderer/pure/overlay.ts and the envelope validation in
// src/main/ipc-core.js (keep the three in lockstep). Absent on old settings
// files -> 'top-left'; a garbage value degrades to 'top-left' at the STORE.
const OVERLAY_POSITIONS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'];
// M5: the RTSS overlay scale range (mirrored in pure/overlay.ts). The
// persisted values map to RTSS's quarter-size font grid.
const OVERLAY_SCALE_MIN = 0.5;
const OVERLAY_SCALE_MAX = 2.0;
const OVERLAY_SCALE_STEP = 0.25;

// M24: the overlay THEME ids - the persisted-truth owner of the list (the
// OVERLAY_POSITIONS pattern). The renderer mirror lives in
// src/renderer/pure/overlay.ts and the envelope validation in
// src/main/ipc-core.js (keep the three in lockstep). Absent on old settings
// files -> 'classic' (the stock theme). A stored 'arc' is ignored at read
// time and a garbage value degrades to 'classic' at the STORE.
const OVERLAY_THEMES = ['classic', 'arc'];
const OVERLAY_THEME_DEFAULT = 'classic';

// The overlay renderer is additive so older settings files keep their
// existing envelope. Missing values intentionally resolve to the native RTSS
// path everywhere; the hook-free Arc Power Overlay is opt-in.
export const OVERLAY_RENDERERS = ['rtss', 'arcpower'];

// The legacy persisted spelling of the Arc Power Overlay provider. It is read
// so a settings.json written before the rename keeps showing the same overlay
// after upgrade, and it is never written again.
const LEGACY_OVERLAY_RENDERER = 'capframex';

/** Canonical overlay provider id, or null for an unknown value. */
export function normalizeOverlayRenderer(value) {
  if (value === LEGACY_OVERLAY_RENDERER) return 'arcpower';
  return typeof value === 'string' && OVERLAY_RENDERERS.includes(value) ? value : null;
}

// M23: the ADVANCED overlay's anchored-edge ids - the persisted-truth owner
// of the list (the OVERLAY_POSITIONS pattern). The renderer mirror lives in
// src/renderer/pure/overlay.ts and the envelope validation in
// src/main/ipc-core.js (keep the three in lockstep). Absent on old settings
// files -> 'right' (Adrenaline opens on the right); a garbage value degrades
// to 'right' at the STORE. NO scale key - the panel is a fixed compact size.
const ADVANCED_OVERLAY_POSITIONS = ['left', 'right'];

// Monitoring log fields are additive so old settings files retain their
// existing shape. An explicit empty array is valid (log no metrics), while a
// malformed/non-array value falls back to the complete set.
const MONITOR_LOG_METRICS = [
  'gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temperature', 'gpu-power', 'gpu-fan',
  'gpu-vram', 'gpu-memory-clock', 'gpu-vram-temperature',
  'cpu-util', 'cpu-clock', 'cpu-temperature', 'cpu-power',
  'system-memory', 'system-memory-capacity',
  'fps', 'frame-time', 'fps-average', 'fps-1-low', 'fps-0.1-low', 'fps-p99',
];

/** Additive log directory: only a non-empty absolute Win32 path survives. */
export function normalizeMonitorLogDir(v) {
  return typeof v === 'string' && /^[A-Za-z]:[\\/]|^\\\\/.test(v) ? v : undefined;
}

function normalizeMonitorLogMetrics(v) {
  if (!Array.isArray(v)) return [...MONITOR_LOG_METRICS];
  const allowed = new Set(MONITOR_LOG_METRICS);
  const seen = new Set();
  return v.filter((metric) => {
    if (typeof metric !== 'string' || !allowed.has(metric) || seen.has(metric)) return false;
    seen.add(metric);
    return true;
  });
}

// M6: the canonical overlay stat ids - the persisted-truth owner of the
// list (the OVERLAY_POSITIONS pattern). The renderer mirror lives in
// src/renderer/pure/overlay.ts and the envelope validation in
// src/main/ipc-core.js (keep the three in lockstep). Absent on old settings
// files -> the M17g DEFAULT set (the user's 11 ON / the others OFF - the
// M6 full-set default FLIPS); a garbage
// value degrades to the full set at the STORE.
// M7a: 'fps-1pct-low' + 'fps-99pct' (the 1% Low / 99% FPS row stats) ride
// the list right after the M12 AVG / 0.1% Low pair (ipc-core imports this
// list - the ids propagate automatically).
// M10a: 'api' (the foreground-window Graphics-API badge) rides AFTER
// 'fps-99pct' - the tickbox renders after '99% FPS' while the badge
// renders in its OWN standalone overlay row (M13: the apiLine - the api
// field LEFT the FPS row; the row order and the tickbox order are
// independent - the apiLine content is explicit in pure/overlay.ts).
// M12: 'fps-avg' + 'fps-01pct-low' (the window-AVG / 0.1% Low row stats)
// ride right after 'fps' (the row field order) and 'memory-util' (the
// Memory row) joins after the CPU stats; 'gpu-vram' stays where it was -
// it now feeds the standalone VRAM row.
// M13: 'cpu-power' (the CPU wattage field) joins right after 'cpu-temp'
// (the insertion shifts 'memory-util' one slot later).
// M16: 'gpu-voltage' (the standalone Voltage row) joins after 'gpu-clock';
// 'gpu-mem-clock' LEFT the GPU row (it now leads the VRAM row) and
// 'gpu-vram-temp' (the VRAM row's trailing field) closes the GPU stats.
const OVERLAY_STAT_IDS = [
  'fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'api', 'cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power',
  'memory-util', 'gpu-util', 'gpu-clock', 'gpu-voltage',
  'gpu-temp', 'gpu-power', 'gpu-fan', 'gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp', 'frametime',
];
// M17g (the user's stock overlay settings): the DEFAULT overlayStats set -
// the user's 11 ON (fps, api, cpu-util, cpu-temp, cpu-power, memory-util,
// gpu-util, gpu-temp, gpu-power, gpu-vram, frametime) / the OTHERS OFF.
// Absent on old settings files -> this set (the M6 full-set default FLIPS);
// a garbage value degrades to it at the STORE. The lockstep owner of the
// constant is renderer/pure/overlay.ts (keep both in lockstep); the renderer
// mirror's normalizeOverlayStats (:210-211) + overlay-settings.ts + types.ts
// ride the same default.
// M25: reordered by category (CPU / RAM / GPU / VRAM / FPS / API).
const OVERLAY_STATS_DEFAULT = [
  'cpu-util', 'cpu-temp', 'cpu-power',
  'memory-util',
  'gpu-util', 'gpu-temp', 'gpu-power', 'gpu-vram',
  'fps', 'api', 'frametime',
];
// M6: the stock overlay text color (white - the M5 pre-color default).
const OVERLAY_COLOR_DEFAULT = '#ffffff';
// M7b: the overlay background box (the Appearance card's Background
// section) - the box color defaults to black and the opacity to 0.5 (a
// translucent box behind the HUD); garbage degrades to these at the STORE.
const OVERLAY_BG_COLOR_DEFAULT = '#000000';
const OVERLAY_BG_OPACITY_DEFAULT = 0.5;
// M145: the ReLive/Shadowplay-style recording status pill is opt-in. A stock
// profile starts with it off; an explicit saved true remains enabled.
const OVERLAY_RECORDING_PILL_DEFAULT = false;
// Recording/Instant Replay desktop toasts are a separate opt-in surface.
// Keep the stock profile quiet until the user explicitly enables them.
const RECORDING_TOASTS_DEFAULT = false;
// M17e: the telemetry push cadence range + default (100-2000 ms, step 50).
// The persisted-truth owner; the renderer slider + ipc-core patch validation
// mirror the clamp. Absent on old files or invalid input uses the shared 600 ms
// telemetry default.
const OVERLAY_POLL_MS_DEFAULT = TELEMETRY_POLL_MS_DEFAULT;
const OVERLAY_POLL_MS_MIN = 100;
const OVERLAY_POLL_MS_MAX = 2000;
// M35: durable overlay GPU selection uses stable PCI/BDF device keys. Null
// means the legacy/default "monitor every enumerated GPU" behavior; an empty
// array is normalized to null so the overlay always has a useful target.
function normalizeOverlayDeviceKeys(v) {
  if (!Array.isArray(v)) return null;
  const seen = new Set();
  const out = [];
  for (const key of v) {
    if (typeof key === 'string' && key.length > 0 && key.length <= 256 && !seen.has(key)) {
      seen.add(key);
      out.push(key);
    }
  }
  return out.length > 0 ? out : null;
}

// M152: tuning profiles are bound to a physical adapter, not the volatile
// session id. Keep these helpers deliberately small and fail-closed: a bad
// persisted key must never make a profile land on the first enumerated GPU.
function normalizeProfileGpuKey(v) {
  return typeof v === 'string' && v.length > 0 && v.length <= 256 ? v : null;
}

function normalizeProfileGpuLabel(v) {
  return typeof v === 'string' && v.trim().length > 0 && v.length <= 256 ? v.trim() : null;
}

function normalizeActiveProfileIds(v) {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return {};
  const out = {};
  for (const [deviceKey, profileId] of Object.entries(v)) {
    if (normalizeProfileGpuKey(deviceKey) && isValidProfileId(profileId)) {
      out[deviceKey] = profileId;
    }
  }
  return out;
}

/** Normalize the per-physical-GPU Stock/Advanced tuning modes. */
function normalizeOcModes(v) {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return {};
  const out = {};
  for (const [deviceKey, mode] of Object.entries(v)) {
    if (normalizeProfileGpuKey(deviceKey) && (mode === 'stock' || mode === 'advanced')) {
      out[deviceKey] = mode;
    }
  }
  return out;
}

/**
 * Resolve the active tuning profiles without collapsing a multi-GPU map to
 * the legacy scalar slot. The scalar remains a compatibility fallback for
 * profiles created before per-GPU identity existed.
 * @param {{activeProfileId?: string|null, activeProfileIds?: Record<string,string>}} settings
 * @param {Array<{id: string, deviceKey?: string|null}>} profiles
 * @returns {Array<{profileId: string, deviceKey: string|null, profile: object}>}
 */
export function activeProfileEntries(settings, profiles) {
  const byId = new Map((Array.isArray(profiles) ? profiles : []).map((p) => [p.id, p]));
  const out = [];
  const seen = new Set();
  const seenKeys = new Set();
  for (const [deviceKey, profileId] of Object.entries(normalizeActiveProfileIds(settings?.activeProfileIds))) {
    const profile = byId.get(profileId);
    if (!profile || seen.has(profileId)) continue;
    const profileKey = normalizeProfileGpuKey(profile.deviceKey);
    // A keyed profile can only be active for its own physical adapter. An
    // unbound legacy profile may be carried by the map while it is migrated.
    if (profileKey && profileKey !== deviceKey) continue;
    const effectiveKey = profileKey ?? deviceKey;
    if (seenKeys.has(effectiveKey)) continue;
    seen.add(profileId);
    seenKeys.add(effectiveKey);
    out.push({ profileId, deviceKey: effectiveKey, profile });
  }
  const legacyId = isValidProfileId(settings?.activeProfileId) ? settings.activeProfileId : null;
  const legacy = legacyId ? byId.get(legacyId) : null;
  if (legacy && !seen.has(legacy.id)) {
    const profileKey = normalizeProfileGpuKey(legacy.deviceKey);
    if (profileKey && seenKeys.has(profileKey)) return out;
    seen.add(legacy.id);
    if (profileKey) seenKeys.add(profileKey);
    out.push({ profileId: legacy.id, deviceKey: profileKey, profile: legacy });
  }
  return out;
}


export { THEMES, OVERLAY_POSITIONS, OVERLAY_STAT_IDS, OVERLAY_STATS_DEFAULT, OVERLAY_COLOR_DEFAULT, OVERLAY_POLL_MS_DEFAULT, OVERLAY_THEMES, OVERLAY_THEME_DEFAULT, OVERLAY_RECORDING_PILL_DEFAULT, MONITOR_LOG_METRICS, normalizeMonitorLogMetrics, normalizeActiveProfileIds, normalizeOcModes, normalizeProfileGpuKey, normalizeProfileGpuLabel };

function defaultDataDir() {
  return path.join(process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming'), 'ArcPower');
}

/** M6: clamp a scale value to the slider's range (garbage degrades to 1.0). */
function clampOverlayScale(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : 1.0;
  const clamped = Math.min(OVERLAY_SCALE_MAX, Math.max(OVERLAY_SCALE_MIN, n));
  return Math.round(clamped / OVERLAY_SCALE_STEP) * OVERLAY_SCALE_STEP;
}

/** M7b: clamp the background opacity to 0..1 (garbage degrades to the 0.5
 *  default - the same clamp semantics as the scale slider). */
function clampOverlayBgOpacity(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : OVERLAY_BG_OPACITY_DEFAULT;
  return Math.min(1, Math.max(0, n));
}

/** M17e: clamp the overlay polling rate to the slider's 100-2000 ms range
 *  (garbage degrades to the shared 600 ms default; the same clamp semantics as
 *  the scale slider; the slider cannot produce an out-of-range value). */
function clampOverlayPollMs(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : OVERLAY_POLL_MS_DEFAULT;
  return Math.min(OVERLAY_POLL_MS_MAX, Math.max(OVERLAY_POLL_MS_MIN, Math.round(n)));
}

/** M6: normalize a raw overlayStats value - an array of KNOWN ids, deduped
 *  (order preserved); absent/garbage -> the DEFAULT set (M17g: the user's
 *  11 ON / the others OFF - the M6 full-set default FLIPS).
 *  The store mirror of the renderer's normalizeOverlayStats.
 *  M16 (B1): this normalize is deliberately FILTER-ONLY - the one-time
 *  upgrade of PERSISTED pre-M16 lists (gaining 'gpu-voltage' +
 *  'gpu-vram-temp') runs in the store's v2 -> v3 schema migration, NOT
 *  here. A save-path union would resurrect a stat the user just unchecked
 *  (the tickbox round trip). A file at v3 already carries the user's
 *  choices; the migration ran exactly once. */
function normalizeOverlayStats(v) {
  if (!Array.isArray(v)) return [...OVERLAY_STATS_DEFAULT];
  const seen = new Set();
  const out = [];
  for (const id of v) {
    if (typeof id === 'string' && OVERLAY_STAT_IDS.includes(id) && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  return out;
}

/**
 * @typedef {import('../backend/backend.interface.js').Profile} Profile
 */

export class ProfileStore {
  /**
   * @param {{ dir?: string, ocModeDefault?: 'stock'|'advanced' }} opts -
   *   dir defaults to %APPDATA%\ArcPower; ocModeDefault is the mode used
   *   while settings.json has no persisted ocMode (M3-C-E: real product
   *   default 'stock', mock/ui-verify default 'advanced').
   */
  constructor(opts = {}) {
    this.dir = opts.dir ?? defaultDataDir();
    this.ocModeDefault = opts.ocModeDefault === 'advanced' ? 'advanced' : 'stock';
    this.profilesPath = path.join(this.dir, 'profiles.json');
    this.settingsPath = path.join(this.dir, 'settings.json');
    // M4-D2 (§1 close-to-tray fix): the in-memory settings cache. The REAL
    // bug was main.js's close handler reading settings ASYNC (loadSettings
    // .then) and calling event.preventDefault() too late - the window had
    // already closed. The close handler now reads loadSettingsSync()
    // SYNCHRONOUSLY. The cache is initialized by the first loadSettings
    // (and refreshed by every subsequent one); saveSettings updates it in
    // the same write, so the sync view never lags the persisted truth.
    this._settingsCache = null;
    // Slice A fingerprint caches: the game-tuning poll (400 ms) re-reads
    // profiles/settings/catalog every tick. Keyed by stat fingerprint
    // (ino/mtimeMs/size/ctimeMs), dropped before every write through this
    // store, so an unchanged file costs one stat instead of read+parse.
    this._profilesCache = null;
    this._settingsFingerprint = null;
    this._settingsWriteQueue = Promise.resolve();
  }

  _ensureDir() {
    fs.mkdirSync(this.dir, { recursive: true });
  }

  _fileFingerprint(filePath) {
    try {
      const s = fs.statSync(filePath);
      return `${s.ino}:${s.mtimeMs}:${s.size}:${s.ctimeMs}`;
    } catch {
      return null;
    }
  }

  /**
   * Atomic write: temp file in the same directory, fsync'd, then renamed
   * over the target (same volume -> atomic replace). The fsync before the
   * rename guarantees the renamed file is flushed to disk - a power loss
   * right after the rename cannot leave an empty/unflushed target. A stale
   * .tmp from a previous crash is cleaned up.
   * @param {string} filePath
   * @param {object} data
   */
  _writeAtomic(filePath, data) {
    // Drop fingerprint caches BEFORE the write: a failed write must never
    // leave mutated-but-unpersisted data servable from cache. The settings
    // fingerprint is re-stamped by _saveSettingsNow after a landed write;
    // the value cache (_settingsCache) itself is refreshed there too.
    if (filePath === this.profilesPath) this._profilesCache = null;
    if (filePath === this.settingsPath) this._settingsFingerprint = null;
    this._ensureDir();
    const tmp = `${filePath}.tmp`;
    const fd = fs.openSync(tmp, 'w');
    try {
      fs.writeFileSync(fd, JSON.stringify(data, null, 2));
      fs.fsyncSync(fd);
    } finally {
      fs.closeSync(fd);
    }
    fs.renameSync(tmp, filePath);
  }

  /**
   * Read + migrate a store file. Missing file -> null; newer/unknown schema
   * -> throw; corrupt JSON -> throw. When a migration actually ran, the
   * migrated data is persisted back (one-time upgrade on load).
   * @param {string} filePath
   * @param {'profiles'|'settings'} kind
   * @returns {object|null}
   */
  _readMigrated(filePath, kind) {
    if (!fs.existsSync(filePath)) return null;
    // Clean up any stale temp from a crashed writer before the next write.
    const tmp = `${filePath}.tmp`;
    if (fs.existsSync(tmp)) { try { fs.unlinkSync(tmp); } catch { /* best effort */ } }
    const raw = fs.readFileSync(filePath, 'utf8');
    let data;
    try {
      // M4-D2 (reported): tolerate a UTF-8 BOM - a settings/profiles
      // file saved by a third-party tool with a BOM (or an editor save)
      // must never brick every settings operation with an opaque parse
      // error. The app's own writer never emits a BOM.
      data = JSON.parse(raw.charCodeAt(0) === 0xFEFF ? raw.slice(1) : raw);
    } catch (err) {
      throw new Error(`Cannot load ${path.basename(filePath)}: invalid JSON (${err.message})`);
    }
    const pre = data.schemaVersion ?? 0;
    const migrated = migrateStoreData(data, kind);
    if (pre !== migrated.schemaVersion) this._writeAtomic(filePath, migrated);
    return migrated;
  }

  /**
   * @returns {Promise<Profile[]>}
   */
  async loadProfiles() {
    const fingerprint = this._fileFingerprint(this.profilesPath);
    if (fingerprint !== null && this._profilesCache?.fingerprint === fingerprint) {
      return this._profilesCache.profiles;
    }
    const data = this._readMigrated(this.profilesPath, 'profiles');
    if (data === null) return [];
    if (!Array.isArray(data.profiles)) {
      throw new Error('profiles.json is missing the "profiles" array');
    }
    // Fingerprint AFTER the read: a schema migration inside _readMigrated
    // persists a rewritten file, and the cache must key on that content.
    // Callers receive the cached array by reference (the same sharing
    // loadSettings already had with _settingsCache): the store's own
    // mutate-then-save paths write synchronously, and _writeAtomic drops
    // the cache before writing, so a failed save cannot serve stale data.
    this._profilesCache = { fingerprint: this._fileFingerprint(this.profilesPath), profiles: data.profiles };
    return data.profiles;
  }

  /**
   * @param {Profile[]} profiles
   */
  async saveProfiles(profiles) {
    this._writeAtomic(this.profilesPath, { schemaVersion: SCHEMA_VERSION, profiles });
  }

  /**
   * @param {Profile} profile
   */
  async saveProfile(profile) {
    const profiles = await this.loadProfiles();
    const idx = profiles.findIndex((p) => p.id === profile.id);
    const existing = idx >= 0 ? profiles[idx] : null;
    const normalized = {
      ...profile,
      schemaVersion: SCHEMA_VERSION,
      ...(profile.deviceKey !== undefined || existing?.deviceKey !== undefined
        ? { deviceKey: normalizeProfileGpuKey(profile.deviceKey ?? existing?.deviceKey) }
        : {}),
      ...(profile.deviceName !== undefined || existing?.deviceName !== undefined
        ? { deviceName: normalizeProfileGpuLabel(profile.deviceName ?? existing?.deviceName) }
        : {}),
    };
    if (idx >= 0) profiles[idx] = normalized;
    else profiles.push(normalized);
    await this.saveProfiles(profiles);
  }

  /**
   * Update only a profile's tuning settings when the complete row opened by
   * the editor is still current. This synchronous read/compare/write is one
   * event-loop turn, so callers cannot race a delete or upsert between the
   * stale check and the atomic file replacement.
   */
  async updateProfileSettingsIfUnchanged({ id, deviceKey, expectedProfile, settings }) {
    const data = this._readMigrated(this.profilesPath, 'profiles');
    const profiles = data === null ? [] : data.profiles;
    if (!Array.isArray(profiles)) throw new Error('profiles.json is missing the "profiles" array');
    const matches = profiles
      .map((profile, index) => ({ profile, index }))
      .filter(({ profile }) => profile?.id === id);
    if (matches.length === 0) return { status: 'conflict', reason: 'not-found' };
    if (matches.length !== 1) return { status: 'conflict', reason: 'ambiguous' };
    const { profile: current, index } = matches[0];
    if (current?.deviceKey !== deviceKey || expectedProfile?.deviceKey !== deviceKey) {
      return { status: 'conflict', reason: 'owner-mismatch' };
    }
    if (!isDeepStrictEqual(current, expectedProfile)) return { status: 'conflict', reason: 'stale' };
    if (current.settings !== undefined && current.settings !== null
      && (typeof current.settings !== 'object' || Array.isArray(current.settings))) {
      throw new Error('Saved profile settings are not an object and cannot be edited safely.');
    }

    const editableKeys = [
      'powerLimitW', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz', 'tempLimitC',
      'vramFreqOffsetGts', 'vramVoltOffsetV', 'gpuLock', 'fanMode', 'fanCurve', 'fixedFanPct',
    ];
    const mergedSettings = current.settings && typeof current.settings === 'object' && !Array.isArray(current.settings)
      ? { ...current.settings }
      : {};
    for (const key of editableKeys) delete mergedSettings[key];
    for (const [key, value] of Object.entries(settings)) {
      if (editableKeys.includes(key)) mergedSettings[key] = value;
    }
    if (isDeepStrictEqual(current.settings ?? {}, mergedSettings)) return { status: 'updated' };

    const updatedProfiles = profiles.slice();
    updatedProfiles[index] = { ...current, settings: mergedSettings };
    this._writeAtomic(this.profilesPath, { schemaVersion: SCHEMA_VERSION, profiles: updatedProfiles });
    return { status: 'updated' };
  }

  /**
   * @param {string} id
   * @returns {Promise<boolean>} true when a profile was deleted
   */
  async deleteProfile(id) {
    const profiles = await this.loadProfiles();
    const next = profiles.filter((p) => p.id !== id);
    if (next.length === profiles.length) return false;
    await this.saveProfiles(next);
    return true;
  }

  /**
   * PCI/BDF identity. Legacy files with only deviceId remain readable but
   * are explicitly unverified and are resolved to the sorted preferred GPU.
   * device-set is the ONLY writer (profiles-settings-save carries both
   * values read-modify-write so it cannot clobber the selection).
   * M5: the software-overlay fields (overlayEnabled/overlayHotkeyLetter/
   * overlayPosition/overlayScale) - absent on old files -> the defaults.
   * M6: overlayColor + overlayStats ride the same mechanism (stock white +
   * the full stat set when absent).
   * M7b: overlayBgEnabled/overlayBgColor/overlayBgOpacity (the background
   * box) ride it too (off / #000000 / 0.5 when absent).
   * M17b: overlayChipNames (the chip-name row labels) rides it too (off =
   * the stock 'CPU '/'GPU ' prefixes when absent).
   * M17e: overlayPollMs (the overlay telemetry push cadence) rides it too
   * (the shared 600 ms default when absent).
   * M24: overlayTheme (the overlay THEME - the Intel-Arc harness redesign
   * vs the classic HUD) rides it too ('arc' when absent - the redesign IS
   * the product default).
   * M145: overlayRecordingPill (the live recording/replay status indicator)
   * rides it too (disabled when absent; users opt in from Recording).
   * M23: the ADVANCED overlay fields (advancedOverlayEnabled/
   * advancedOverlayHotkeyLetter/advancedOverlayPosition) - absent on old
   * files -> the defaults (off / 'P' / 'right'; the M5 overlaySettings
   * pattern, NO schema bump - NO scale key, the panel is a fixed compact
   * size).
   * @returns {Promise<{ waiverAccepted: boolean, ocOnBoot: boolean, activeProfileId: string|null, activeProfileIds?: Record<string,string>, ocMode: 'stock'|'advanced', ocModes?: Record<string,'stock'|'advanced'>, advancedModeAccepted: boolean, startWithWindows: boolean, rtssOnBoot?: boolean, lastSeenChangelogVersion?: string, startMinimized: boolean, closeToTray: boolean, monitorLogToFile: boolean, monitorLogMetrics?: string[], monitorLogDir?: string, deviceId: number|null, theme: 'classic'|'dark'|'midnight'|'light'|'red'|'yellow', overlayEnabled: boolean, overlayRenderer?: 'rtss'|'arcpower', overlayHotkeyLetter: string, overlayPosition: string, overlayScale: number, overlayColor: string, overlayLabelColor: string, overlayValueColor: string, overlayTemperatureUnit: 'C'|'F', overlayStats: string[], overlayBgEnabled: boolean, overlayBgColor: string, overlayBgOpacity: number, overlayChipNames: boolean, overlayPollMs: number, overlayTheme: 'classic'|'arc', overlayRecordingPill: boolean, recordingToastsEnabled: boolean, advancedOverlayEnabled: boolean, advancedOverlayHotkeyLetter: string, advancedOverlayPosition: 'left'|'right' }>}
   */
  async loadSettings() {
    if (this._settingsCache && this._settingsFingerprint !== null
      && this._settingsFingerprint === this._fileFingerprint(this.settingsPath)) {
      return this._settingsCache;
    }
    const data = this._readMigrated(this.settingsPath, 'settings');
    const settings = this._settingsFromData(data);
    this._settingsCache = settings;
    this._settingsFingerprint = this._fileFingerprint(this.settingsPath);
    return settings;
  }

  /**
   * M4-D2 (§1): the SYNC settings read - serves the in-memory cache
   * (initialized by the first loadSettings / updated by every
   * saveSettings). Used by main.js's window close handler where an async
   * read races the close: preventDefault() must run in the same tick.
   * Returns null when no settings have been loaded or saved yet (the
   * caller degrades to the default close behavior - never blocks).
   * @returns {object|null}
   */
  loadSettingsSync() {
    return this._settingsCache ? { ...this._settingsCache } : null;
  }

  /**
   * M4-D2: normalize one raw settings file into the canonical shape (the
   * absent-field defaults mechanism - no schema bump).
   * @param {object|null} data
   */
  _settingsFromData(data) {
    if (data === null) {
      return {
        waiverAccepted: false, ocOnBoot: false, activeProfileId: null,
        ocMode: this.ocModeDefault, advancedModeAccepted: false,
        startWithWindows: false, startMinimized: false, closeToTray: false,
        monitorLogToFile: false,
        deviceId: null,
        deviceKey: null,
        // keep in sync with DEFAULT_THEME (pure/theme.ts); enforced by test/theme-mirror.test.js
        theme: 'classic',
        // M5: the software-overlay settings. Absent on old files -> the
        // defaults (enabled off, letter 'O', top-left, scale 1.0 - the same
        // absent-field mechanism, NO schema bump).
        overlayEnabled: false,
        overlayHotkeyLetter: 'Alt+F8',
        postprocessScaleHotkey: 'Alt+F10',
        overlayPosition: 'top-left',
        overlayScale: 1.0,
        // M6: the color defaults to the stock white '#ffffff' and the stats
        // to the M17g DEFAULT set (the user's 11 ON / the others OFF - the
        // M6 full-set default FLIPS) - same absent-field mechanism.
        overlayColor: OVERLAY_COLOR_DEFAULT,
        overlayLabelColor: OVERLAY_COLOR_DEFAULT,
        overlayValueColor: OVERLAY_COLOR_DEFAULT,
        overlayTemperatureUnit: 'C',
        overlayStats: [...OVERLAY_STATS_DEFAULT],
        overlayDeviceKeys: null,
        // M7b: the background box - absent -> off, black, 0.5 opacity (the
        // same absent-field mechanism, NO schema bump).
        overlayBgEnabled: false,
        overlayBgColor: OVERLAY_BG_COLOR_DEFAULT,
        overlayBgOpacity: OVERLAY_BG_OPACITY_DEFAULT,
        // M17b: the chip-name row labels - absent -> off (the stock
        // 'CPU '/'GPU ' prefixes; the same absent-field mechanism, NO
        // schema bump - the overlay renderer reads the pushed setting).
        overlayChipNames: false,
        // M17e: the overlay polling-rate - absent -> the shared 600 ms default
        // (the same absent-field mechanism; the telemetry-service default).
        overlayPollMs: OVERLAY_POLL_MS_DEFAULT,
        // M24: the overlay theme - absent -> 'classic' (the stock theme).
        overlayTheme: OVERLAY_THEME_DEFAULT,
        // M145: absent on old settings files -> disabled; users opt in from the
        // recording/replay indicator without changing any capture behavior.
        overlayRecordingPill: OVERLAY_RECORDING_PILL_DEFAULT,
        recordingToastsEnabled: RECORDING_TOASTS_DEFAULT,
        arcSleep: { ...ARC_SLEEP_DEFAULTS },
        arcSleepFrameLimitBase: null,
        arcSleepJournal: null,
        arcSleepPendingBaseDisable: false,
        arcSleepPendingBaseDisableExpected: null,
        // M23: the ADVANCED overlay - absent -> off, the letter 'P' (the
        // stock Adrenaline shortcut), anchored right (the same absent-field
        // mechanism, NO schema bump; NO scale key - the panel is a fixed
        // compact size).
        advancedOverlayEnabled: false,
        advancedOverlayHotkeyLetter: 'Alt+F9',
        advancedOverlayPosition: 'right',
      };
    }
    const out = {
      waiverAccepted: data.waiverAccepted === true,
      ocOnBoot: data.ocOnBoot === true,
      activeProfileId: typeof data.activeProfileId === 'string' ? data.activeProfileId : null,
      // M3-C-E: absent ocMode follows the store default (stock for the real
      // product, advanced for mock/ui-verify); a persisted value always wins.
      ocMode: data.ocMode === 'advanced' || data.ocMode === 'stock' ? data.ocMode : this.ocModeDefault,
      // M4-B: the Advanced OC Mode warning is accepted ONCE and
      // persisted - a re-boot must not re-ask. Absent on old files -> false.
      advancedModeAccepted: data.advancedModeAccepted === true,
      // M4-D: the Settings-tab fields. Absent on old files -> false (same
      // absent-field default mechanism as ocMode/advancedModeAccepted).
      startWithWindows: data.startWithWindows === true,
      startMinimized: data.startMinimized === true,
      closeToTray: data.closeToTray === true,
      // M4-D2: the Monitoring "Log to file" toggle (same mechanism).
      monitorLogToFile: data.monitorLogToFile === true,
      // M4-F/M29: numeric-only settings remain readable but unverified until
      // boot resolution writes the matching durable PCI/BDF key.
      deviceId: Number.isInteger(data.deviceId) && data.deviceId >= 0 ? data.deviceId : null,
      deviceKey: typeof data.deviceKey === 'string' && data.deviceKey.length > 0 ? data.deviceKey : null,
      theme: THEMES.includes(data.theme) ? data.theme : 'classic',
      overlayEnabled: data.overlayEnabled === true,
      overlayHotkeyLetter: data.overlayHotkeyLetter === 'None' ? 'None' : typeof data.overlayHotkeyLetter === 'string'
        && (/^[A-Za-z]$/.test(data.overlayHotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/.test(data.overlayHotkeyLetter))
        ? data.overlayHotkeyLetter
        : 'Alt+F8',
      postprocessScaleHotkey: typeof data.postprocessScaleHotkey === 'string'
        && /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/.test(data.postprocessScaleHotkey)
        ? data.postprocessScaleHotkey
        : 'Alt+F10',
      overlayPosition: OVERLAY_POSITIONS.includes(data.overlayPosition)
        ? data.overlayPosition
        : 'top-left',
      overlayScale: clampOverlayScale(data.overlayScale),
      overlayColor: typeof data.overlayColor === 'string'
        && /^#[0-9a-fA-F]{6}$/.test(data.overlayColor)
        ? data.overlayColor
        : OVERLAY_COLOR_DEFAULT,
      overlayLabelColor: typeof data.overlayLabelColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(data.overlayLabelColor)
        ? data.overlayLabelColor : (typeof data.overlayColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(data.overlayColor) ? data.overlayColor : OVERLAY_COLOR_DEFAULT),
      overlayValueColor: typeof data.overlayValueColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(data.overlayValueColor)
        ? data.overlayValueColor : (typeof data.overlayColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(data.overlayColor) ? data.overlayColor : OVERLAY_COLOR_DEFAULT),
      // Temperature telemetry is always stored in Celsius; the overlay unit
      // is a shared display preference and defaults to Celsius for old files.
      overlayTemperatureUnit: data.overlayTemperatureUnit === 'F' ? 'F' : 'C',
      // M35: absent means all enumerated GPUs; a saved list is keyed by
      // durable hardware identity rather than volatile enumeration indexes.
      overlayDeviceKeys: normalizeOverlayDeviceKeys(data.overlayDeviceKeys),
      // M6: the enabled stat ids - known ids only, deduped; absent/garbage
      // degrades to the M17g DEFAULT set (the user's 11 ON / the others
      // OFF - the M6 full-set default FLIPS).
      overlayStats: normalizeOverlayStats(data.overlayStats),
      // M7b: the background box - enabled off / black / 0.5 opacity when
      // absent; a garbage value degrades to the default - never a crash.
      overlayBgEnabled: data.overlayBgEnabled === true,
      overlayBgColor: typeof data.overlayBgColor === 'string'
        && /^#[0-9a-fA-F]{6}$/.test(data.overlayBgColor)
        ? data.overlayBgColor
        : OVERLAY_BG_COLOR_DEFAULT,
      overlayBgOpacity: clampOverlayBgOpacity(data.overlayBgOpacity),
      // M17b: the chip-name row labels - absent on old files -> false (the
      // stock 'CPU '/'GPU ' prefixes; a garbage value degrades to false -
      // never a crash).
      overlayChipNames: data.overlayChipNames === true,
      // M17e: the overlay polling-rate - absent on old files -> the shared
      // 600 ms default (a garbage value degrades to 600 - never a crash,
      // never an out-of-range cadence).
      overlayPollMs: clampOverlayPollMs(data.overlayPollMs),
      // M24: the overlay theme - classic is the stock theme. A stored
      // 'arc' is ignored at read time; a garbage value degrades to classic.
      overlayTheme: OVERLAY_THEME_DEFAULT,
      // M145: the status pill is on only when explicitly enabled; missing or
      // garbage values keep the stock opt-in default off.
      overlayRecordingPill: data.overlayRecordingPill === true,
      // Recording/Instant Replay desktop toasts are independently opt-in;
      // absent or garbage values keep the stock default off.
      recordingToastsEnabled: data.recordingToastsEnabled === true,
      arcSleep: normalizeArcSleepSettings(data.arcSleep),
      arcSleepFrameLimitBase: normalizeArcSleepFrameLimitBase(data.arcSleepFrameLimitBase),
      arcSleepJournal: normalizeArcSleepJournal(data.arcSleepJournal),
      arcSleepPendingBaseDisable: data.arcSleepPendingBaseDisable === true,
      arcSleepPendingBaseDisableExpected: data.arcSleepPendingBaseDisable === true
        ? normalizeArcSleepPendingExpected(data.arcSleepPendingBaseDisableExpected)
        : null,
      // M23: the ADVANCED overlay (the M5 overlaySettings pattern, NO
      // schema bump): enabled off when absent, the letter 'P', anchored
      // 'right'; a garbage value degrades to the default - never a crash.
      // NO scale key - the panel is a fixed compact size.
      advancedOverlayEnabled: data.advancedOverlayEnabled === true,
      advancedOverlayHotkeyLetter: data.advancedOverlayHotkeyLetter === 'None' ? 'None' : typeof data.advancedOverlayHotkeyLetter === 'string'
        && (/^[A-Za-z]$/.test(data.advancedOverlayHotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(data.advancedOverlayHotkeyLetter))
        ? data.advancedOverlayHotkeyLetter
        : 'Alt+F9',
      advancedOverlayPosition: ADVANCED_OVERLAY_POSITIONS.includes(data.advancedOverlayPosition)
        ? data.advancedOverlayPosition
        : 'right',
    };
    // M152: additive per-physical-GPU active profile map. Omit it from old
    // settings envelopes when absent so legacy callers remain byte/shape
    // compatible; once present it is normalized and round-tripped.
    if (data.activeProfileIds !== undefined) out.activeProfileIds = normalizeActiveProfileIds(data.activeProfileIds);
    // Per-GPU tuning modes are additive for the same reason: old settings
    // keep the scalar compatibility mode until a device-specific toggle is
    // saved.
    if (data.ocModes !== undefined) out.ocModes = normalizeOcModes(data.ocModes);
    // Monitoring log selection is additive for the same reason: old settings
    // default to every field, while an explicit [] means log nothing.
    if (data.monitorLogMetrics !== undefined) out.monitorLogMetrics = normalizeMonitorLogMetrics(data.monitorLogMetrics);
    if (normalizeMonitorLogDir(data.monitorLogDir) !== undefined) out.monitorLogDir = normalizeMonitorLogDir(data.monitorLogDir);
    // RTSS startup is additive. Keep the field absent for legacy settings
    // envelopes until the user explicitly changes the new setting, while
    // every consumer treats an absent value as disabled.
    if (data.rtssOnBoot !== undefined) out.rtssOnBoot = data.rtssOnBoot === true;
    if (typeof data.lastSeenChangelogVersion === 'string') out.lastSeenChangelogVersion = data.lastSeenChangelogVersion;
    if (data.overlayRenderer !== undefined) {
      out.overlayRenderer = normalizeOverlayRenderer(data.overlayRenderer) ?? 'rtss';
    }
    return out;
  }

  /**
   * @param {{ waiverAccepted?: boolean, ocOnBoot?: boolean, activeProfileId?: string|null, activeProfileIds?: Record<string,string>, ocMode?: 'stock'|'advanced', ocModes?: Record<string,'stock'|'advanced'>, advancedModeAccepted?: boolean, startWithWindows?: boolean, rtssOnBoot?: boolean, lastSeenChangelogVersion?: string, startMinimized?: boolean, closeToTray?: boolean, monitorLogToFile?: boolean, monitorLogMetrics?: string[], monitorLogDir?: string, deviceId?: number|null, theme?: 'classic'|'dark'|'midnight'|'light'|'red'|'yellow', overlayEnabled?: boolean, overlayRenderer?: 'rtss'|'arcpower', overlayHotkeyLetter?: string, overlayPosition?: string, overlayScale?: number, overlayColor?: string, overlayTemperatureUnit?: 'C'|'F', overlayStats?: string[], overlayDeviceKeys?: string[]|null, overlayBgEnabled?: boolean, overlayBgColor?: string, overlayBgOpacity?: number, overlayChipNames?: boolean, overlayPollMs?: number, overlayTheme?: 'classic'|'arc', overlayRecordingPill?: boolean, recordingToastsEnabled?: boolean, advancedOverlayEnabled?: boolean, advancedOverlayHotkeyLetter?: string, advancedOverlayPosition?: 'left'|'right' }} settings
   */
  _enqueueSettingsWrite(write) {
    const result = this._settingsWriteQueue.then(write);
    this._settingsWriteQueue = result.catch(() => {});
    return result;
  }

  _ensureSettingsLoadedForWrite() {
    if (!this._settingsCache) void this.loadSettings();
  }

  /** Generic settings writes never own the Arc Sleep-specific state fields. */
  saveSettings(settings) {
    return this._enqueueSettingsWrite(() => {
      this._ensureSettingsLoadedForWrite();
      return this._saveSettingsNow(settings, null);
    });
  }

  /** Persist Arc Sleep-owned fields against the latest settings snapshot. */
  saveArcSleepState(patch = {}) {
    return this._enqueueSettingsWrite(() => {
      this._ensureSettingsLoadedForWrite();
      return this._saveSettingsNow({ ...this._settingsCache }, patch);
    });
  }

  /** Persist a normal settings snapshot together with an explicit Arc Sleep policy update. */
  saveSettingsWithArcSleep(settings, arcSleepPatch) {
    return this._enqueueSettingsWrite(() => {
      this._ensureSettingsLoadedForWrite();
      return this._saveSettingsNow(settings, { arcSleep: arcSleepPatch });
    });
  }

  _saveSettingsNow(settings, arcSleepPatch) {
    const persisted = {
      schemaVersion: SCHEMA_VERSION,
      waiverAccepted: settings.waiverAccepted === true,
      ocOnBoot: settings.ocOnBoot === true,
      activeProfileId: settings.activeProfileId ?? null,
      ocMode: settings.ocMode === 'advanced' || settings.ocMode === 'stock' ? settings.ocMode : this.ocModeDefault,
      advancedModeAccepted: settings.advancedModeAccepted === true,
      startWithWindows: settings.startWithWindows === true,
      startMinimized: settings.startMinimized === true,
      closeToTray: settings.closeToTray === true,
      monitorLogToFile: settings.monitorLogToFile === true,
      // Durable PCI/BDF identity; absent/garbage remains unverified.
      deviceId: Number.isInteger(settings.deviceId) && settings.deviceId >= 0 ? settings.deviceId : null,
      deviceKey: typeof settings.deviceKey === 'string' && settings.deviceKey.length > 0 ? settings.deviceKey : null,
      // as 'classic' (the channel already guards patch.theme, so the store
      // fallback only ever sees absent fields on direct callers).
      theme: THEMES.includes(settings.theme) ? settings.theme : 'classic',
      // M5: the software-overlay settings - validated on save like the
      // theme (the channel validates first; the store fallback covers
      // direct callers).
      overlayEnabled: settings.overlayEnabled === true,
      overlayHotkeyLetter: settings.overlayHotkeyLetter === 'None' ? 'None' : typeof settings.overlayHotkeyLetter === 'string'
        && (/^[A-Za-z]$/.test(settings.overlayHotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/.test(settings.overlayHotkeyLetter))
        ? settings.overlayHotkeyLetter
        : 'Alt+F8',
      postprocessScaleHotkey: typeof settings.postprocessScaleHotkey === 'string'
        && /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/.test(settings.postprocessScaleHotkey)
        ? settings.postprocessScaleHotkey
        : 'Alt+F10',
      overlayPosition: OVERLAY_POSITIONS.includes(settings.overlayPosition)
        ? settings.overlayPosition
        : 'top-left',
      overlayScale: clampOverlayScale(settings.overlayScale),
      // M6: the overlay text color - validated on save like the rest (the
      // channel validates first; the store fallback covers direct callers).
      overlayColor: typeof settings.overlayColor === 'string'
        && /^#[0-9a-fA-F]{6}$/.test(settings.overlayColor)
        ? settings.overlayColor
        : OVERLAY_COLOR_DEFAULT,
      overlayLabelColor: typeof settings.overlayLabelColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(settings.overlayLabelColor)
        ? settings.overlayLabelColor
        : typeof settings.overlayColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(settings.overlayColor) ? settings.overlayColor : OVERLAY_COLOR_DEFAULT,
      overlayValueColor: typeof settings.overlayValueColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(settings.overlayValueColor)
        ? settings.overlayValueColor
        : typeof settings.overlayColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(settings.overlayColor) ? settings.overlayColor : OVERLAY_COLOR_DEFAULT,
      overlayTemperatureUnit: settings.overlayTemperatureUnit === 'F' ? 'F' : 'C',
      // M35: null retains the all-GPU default; a non-empty list persists
      // only the user's selected durable hardware keys.
      overlayDeviceKeys: normalizeOverlayDeviceKeys(settings.overlayDeviceKeys),
      overlayStats: normalizeOverlayStats(settings.overlayStats),
      // M7b: the background box - validated on save like the rest (the
      // channel validates first; the store fallback covers direct callers).
      overlayBgEnabled: settings.overlayBgEnabled === true,
      overlayBgColor: typeof settings.overlayBgColor === 'string'
        && /^#[0-9a-fA-F]{6}$/.test(settings.overlayBgColor)
        ? settings.overlayBgColor
        : OVERLAY_BG_COLOR_DEFAULT,
      overlayBgOpacity: clampOverlayBgOpacity(settings.overlayBgOpacity),
      // M17b: the chip-name row labels - validated on save like the rest
      // (the channel validates first; the store fallback covers direct
      // callers - an absent/garbage value persists as false).
      overlayChipNames: settings.overlayChipNames === true,
      // M17e: the overlay polling-rate - clamped to the 100-2000 ms range
      // on save like the scale/opacity (the channel validates first; the
      // store fallback covers direct callers - an absent/garbage value
      // persists as the shared 600 ms default).
      overlayPollMs: clampOverlayPollMs(settings.overlayPollMs),
      // M24: the overlay theme - classic is the stock theme. The channel
      // still accepts the legacy 'arc' value, but the store resolves it to
      // classic so both hosts report the same value.
      overlayTheme: OVERLAY_THEME_DEFAULT,
      // M145: only explicit true enables the live status pill; missing or
      // garbage direct saves receive the stock opt-in default.
      overlayRecordingPill: settings.overlayRecordingPill === true,
      // M23: the ADVANCED overlay - validated on save like the theme (the
      // channel validates first + rejects the hotkey-letter collision at
      // the envelope; the store fallback covers direct callers - an
      // absent/garbage value degrades to the default). NO scale key - the
      // panel is a fixed compact size.
      advancedOverlayEnabled: settings.advancedOverlayEnabled === true,
      advancedOverlayHotkeyLetter: settings.advancedOverlayHotkeyLetter === 'None' ? 'None' : typeof settings.advancedOverlayHotkeyLetter === 'string'
        && (/^[A-Za-z]$/.test(settings.advancedOverlayHotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(settings.advancedOverlayHotkeyLetter))
        ? settings.advancedOverlayHotkeyLetter
        : 'Alt+F9',
      advancedOverlayPosition: ADVANCED_OVERLAY_POSITIONS.includes(settings.advancedOverlayPosition)
        ? settings.advancedOverlayPosition
        : 'right',
      arcSleep: normalizeArcSleepSettings(arcSleepPatch?.arcSleep !== undefined
        ? { ...this._settingsCache.arcSleep, ...arcSleepPatch.arcSleep }
        : this._settingsCache.arcSleep),
    };
    // Monitoring log selection is additive. Do not add the field when a
    // legacy caller did not provide it, but preserve an explicit [] and the
    // cached value across read-modify-write saves.
    const monitorLogMetrics = settings.monitorLogMetrics !== undefined
      ? normalizeMonitorLogMetrics(settings.monitorLogMetrics)
      : this._settingsCache?.monitorLogMetrics;
    if (monitorLogMetrics !== undefined) persisted.monitorLogMetrics = normalizeMonitorLogMetrics(monitorLogMetrics);
    const monitorLogDir = normalizeMonitorLogDir(settings.monitorLogDir) ?? normalizeMonitorLogDir(this._settingsCache?.monitorLogDir);
    if (monitorLogDir !== undefined) persisted.monitorLogDir = monitorLogDir;
    // M152: read-modify-write callers that predate the map (including the
    // existing IPC settings patch) must not erase active profiles for other
    // adapters. An explicit map, including {}, is authoritative; omission
    // retains the last loaded map for compatibility.
    const activeProfileMap = settings.activeProfileIds !== undefined
      ? normalizeActiveProfileIds(settings.activeProfileIds)
      : this._settingsCache?.activeProfileIds;
    if (activeProfileMap !== undefined) persisted.activeProfileIds = normalizeActiveProfileIds(activeProfileMap);
    const ocModeMap = settings.ocModes !== undefined
      ? normalizeOcModes(settings.ocModes)
      : this._settingsCache?.ocModes;
    if (ocModeMap !== undefined) persisted.ocModes = normalizeOcModes(ocModeMap);
    const rtssOnBoot = settings.rtssOnBoot !== undefined
      ? settings.rtssOnBoot === true
      : this._settingsCache?.rtssOnBoot;
    if (rtssOnBoot !== undefined) persisted.rtssOnBoot = rtssOnBoot === true;
    const lastSeenChangelogVersion = typeof settings.lastSeenChangelogVersion === 'string'
      ? settings.lastSeenChangelogVersion
      : typeof this._settingsCache?.lastSeenChangelogVersion === 'string'
        ? this._settingsCache.lastSeenChangelogVersion
        : undefined;
    if (lastSeenChangelogVersion !== undefined) persisted.lastSeenChangelogVersion = lastSeenChangelogVersion;
    const recordingToastsEnabled = settings.recordingToastsEnabled !== undefined
      ? settings.recordingToastsEnabled === true
      : this._settingsCache?.recordingToastsEnabled;
    if (recordingToastsEnabled !== undefined) persisted.recordingToastsEnabled = recordingToastsEnabled === true;
    const overlayRenderer = settings.overlayRenderer !== undefined
      ? (normalizeOverlayRenderer(settings.overlayRenderer) ?? 'rtss')
      : this._settingsCache?.overlayRenderer;
    if (overlayRenderer !== undefined) persisted.overlayRenderer = overlayRenderer;
    const arcSleepFrameLimitBase = Object.hasOwn(arcSleepPatch ?? {}, 'arcSleepFrameLimitBase')
      ? normalizeArcSleepFrameLimitBase(arcSleepPatch.arcSleepFrameLimitBase)
      : (this._settingsCache.arcSleepFrameLimitBase ?? null);
    persisted.arcSleepFrameLimitBase = arcSleepFrameLimitBase;
    const arcSleepJournal = Object.hasOwn(arcSleepPatch ?? {}, 'arcSleepJournal')
      ? normalizeArcSleepJournal(arcSleepPatch.arcSleepJournal)
      : (this._settingsCache.arcSleepJournal ?? null);
    persisted.arcSleepJournal = arcSleepJournal;
    const arcSleepPendingBaseDisable = Object.hasOwn(arcSleepPatch ?? {}, 'arcSleepPendingBaseDisable')
      ? arcSleepPatch.arcSleepPendingBaseDisable === true
      : this._settingsCache.arcSleepPendingBaseDisable === true;
    persisted.arcSleepPendingBaseDisable = arcSleepPendingBaseDisable;
    const arcSleepPendingBaseDisableExpected = arcSleepPendingBaseDisable
      ? (Object.hasOwn(arcSleepPatch ?? {}, 'arcSleepPendingBaseDisableExpected')
        ? normalizeArcSleepPendingExpected(arcSleepPatch.arcSleepPendingBaseDisableExpected)
        : normalizeArcSleepPendingExpected(this._settingsCache.arcSleepPendingBaseDisableExpected))
      : null;
    persisted.arcSleepPendingBaseDisableExpected = arcSleepPendingBaseDisableExpected;
    this._writeAtomic(this.settingsPath, persisted);
    // M4-D2: keep the sync cache in lockstep with the persisted write - the
    // close handler must see the very toggle it just persisted.
    this._settingsFingerprint = this._fileFingerprint(this.settingsPath);
    this._settingsCache = this._settingsFromData({
      ...settings,
      ...(activeProfileMap !== undefined ? { activeProfileIds: activeProfileMap } : {}),
      ...(ocModeMap !== undefined ? { ocModes: ocModeMap } : {}),
      ...(monitorLogMetrics !== undefined ? { monitorLogMetrics } : {}),
      ...(monitorLogDir !== undefined ? { monitorLogDir } : {}),
      ...(rtssOnBoot !== undefined ? { rtssOnBoot } : {}),
      ...(lastSeenChangelogVersion !== undefined ? { lastSeenChangelogVersion } : {}),
      ...(overlayRenderer !== undefined ? { overlayRenderer } : {}),
      arcSleep: persisted.arcSleep,
      ...(arcSleepFrameLimitBase !== undefined ? { arcSleepFrameLimitBase } : {}),
      arcSleepJournal,
      arcSleepPendingBaseDisable,
      arcSleepPendingBaseDisableExpected,
      schemaVersion: SCHEMA_VERSION,
    });
  }
}
