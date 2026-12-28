// Arc Power - IPC handlers factory + payload validation (the security
// surface). Kept electron-free so the whole contract is unit-testable under
// plain `node --test` (no electron import). Registration over ipcMain lives
// in ipc.js.
//
// Contract:
//   - deviceId is a non-negative integer, validated on every handler;
//   - apply-settings payload: plain object, keys ⊆ CONTROLS, values finite
//     numbers / well-formed arrays or objects - anything else is rejected
//     before it can reach the backend;
//   - apply-settings re-clamps scalar values against the device's capability
//     ranges in main (product applies snap to the capability step);
//   - after apply/reset the current settings are always re-read (IGS may
//     have changed OC state between runs) and returned to the caller;
//   - telemetry is owned by main (one TelemetryService per device), pushed
//     to the renderer via the injected `emit`;
//   - the waiver is NEVER auto-accepted for a NEVER-accepted store:
//     waiver-accept is the only path to setWaiverAccepted, and it is called
//     by the renderer only after the user explicitly accepted the dialog.
//     M4-D (PERMANENT acceptance): once the store says accepted (the user
//     accepted once), MAIN silently re-sets the driver waiver + retries the
//     apply ONCE on a waiver-not-set answer - the persisted consent stands,
//     the store is never flipped back to false (persistWaiverLost removed).

import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';
import { execFile } from 'node:child_process';
import { promisify, isDeepStrictEqual } from 'node:util';
import { TelemetryService } from './telemetry/telemetry-service.js';
import { lhmGpuUtilizationTargetIsUnique } from './telemetry/lhm-provider.js';
import { collectHealth } from './health.js';
import { createIntelDriverUpdateService, INTEL_DRIVER_PAGES } from './intel-driver-update.js';
import { CONTROLS, GRAPHICS_FRAME_GEN_OPTIONS, GRAPHICS_FLIP_MODE_OPTIONS, GRAPHICS_LOW_LATENCY_OPTIONS, DISPLAY_QUANTIZATION_OPTIONS, DISPLAY_WIRE_FORMAT_OPTIONS, DISPLAY_BPC_OPTIONS, DISPLAY_SCALING_MODE_OPTIONS, DISPLAY_SCALING_METHOD_OPTIONS, DISPLAY_GLOBAL_VRR_MODE_OPTIONS } from './backend/backend.interface.js';
import { clampAndSnap, clampGpuLock, nearlyEqual, deviceHardwareKey, isIntegratedStyleDevice } from './backend/units.js';
import { isBattlemageGpuName } from '../renderer/pure/hardware-icons.ts';
import { isValidNativeVfCurve } from '../renderer/pure/vf-curve.ts';
import { pnpParts, physicalTargetMatches } from './gpu-inventory.js';
import { withApplyLock as withGpuApplyLock, withBrokerApplyTransaction } from './apply-lock.js';
import { markTemperatureRefusalCacheUnavailable, recordApplyRefusalsSafely, temperatureRefusalCacheFailure, TEMPERATURE_REFUSAL_CACHE_UNAVAILABLE_MESSAGE } from './apply-refusal-cache-state.js';
import { readWindowsPnpLocationSnapshot, resolvePnpDeviceByLiveLocation } from './windows-pnp-location.js';
import { REGISTRY_CATALOG, createMockRegistryCatalog, createMockRegistryState } from './registry-catalog.js';
import { createMockRegistryApply } from './registry-apply.js';
import { createMockStartup } from './startup.js';
import { createMockRtssStartup } from './rtss-startup.js';
import { createMockDriverInfo } from './driver-info.js';
import { createMockSysinfo } from './sysinfo.js';
import { createMockSysStats } from './sys-stats.js';
import { amdComputeUnitsOf } from '../shared/amd-static-info.ts';
import { normalizeArcSleepSettings } from './arc-sleep-policy.js';
import { executeApply, withCapabilityFlags, createNullOldIgcl, ocModeRefusal, refusalPerControl, extendedUnavailableRefusal, extendedUnavailablePerControl, extendedRangesFor, tempCapabilityRefusal, tempCapabilityPerControl, isSysmanPrimaryPowerRequest, wcUnitControls, EXTENDED_UNAVAILABLE_MSG, OC_MODES, OC_MODE_ADVANCED, ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V, applyStateMayHaveChanged } from './apply-routing.js';
import { isElevated as detectElevated } from './elevation.js';
import { THEMES, OVERLAY_POSITIONS, OVERLAY_STAT_IDS, OVERLAY_STATS_DEFAULT, OVERLAY_POLL_MS_DEFAULT, OVERLAY_RENDERERS, normalizeOverlayRenderer, normalizeMonitorLogMetrics, normalizeMonitorLogDir, activeProfileEntries, normalizeActiveProfileIds, normalizeProfileGpuKey } from './store/profile-store.js';
// M17c: the vendor-telemetry lane (non-Intel GPU readouts - NVML/ADL via
// koffi, hook = the no-device telemetry path, mock fixtures under
// RID_MOCK_VENDOR).
import { createVendorTelemetry, mergeSyntheticSample } from './vendor-telemetry/vendor-telemetry.js';
import { physicalTargetOf } from './gpu-inventory.js';
import { displayKeyInNamespace, displayKeySuffix } from './display-identity.js';
import { GameProfileStore, canonicalExePath, mergeGameGpuProfiles, mergeGameGpuProfilePatch, normalizeAssociation, normalizeGameGpuProfile, normalizeGameSettings } from './store/game-profile-store.js';
import { createGameScanAdapter, normalizeScannedApps } from './game-scan.js';
import { validateSafeGameCandidate } from './game-candidate.js';
import { collisionSafeRecordingPath, normalizeRecordingSettings, recordingAbsolutePath, RECORDING_AUDIO_SOURCE_MODES, RECORDING_CAPTURE_COLOR_MODES, RECORDING_CAPTURE_TARGET_TYPES, RECORDING_FPS_MAX, RECORDING_FPS_MIN, RECORDING_MODES, RECORDING_RESOLUTIONS, safeVideoExtension, validateRecordingProcessNames } from './recording-pure.js';
import { closeSafeRecordingFile, isOpaqueClipId, mediaClipUrl, mediaThumbnailUrl, openSafeRecordingFile, resolveSafeRecordingPath, unlinkSafeRecordingFile } from './recording-media.js';
import { createProfileTransferEnvelope, planProfileTransferImport } from './profile-transfer.js';
import { isValidProfileId, normalizeProfileName, MAX_PROFILE_ID_LENGTH } from './store/profile-identity.js';
import { persistReplayClipMetadata, recordingSessionIdOf } from './recording-lifecycle.js';
import { createStabilityLabService } from './stability-lab.js';
import { StabilityStore } from './store/stability-store.js';
import { RTSS_FRAME_LIMIT_RANGE } from './rtss-profile.js';

const require = createRequire(import.meta.url);
// The app version shipped to the renderer for the header line (B3); the
// product path injects app.getVersion() from ipc.js - this is the default
// when no electron app exists (tests).
const PKG_VERSION = require('../../package.json').version ?? '0.0.0';

const RECORDING_PATCH_KEYS = new Set(['location', 'runtimePath', 'mode', 'fps', 'resolution', 'encoderId', 'rateControl', 'bitrateKbps', 'maxBitrateKbps', 'rateControlQuality', 'keyframeIntervalSec', 'targetUsage', 'bFrames', 'captureTarget', 'captureColorMode', 'showCursor', 'replayLengthSec', 'instantReplayAutoStart', 'replayMarkersEnabled', 'hotkeys', 'audio']);
export { recordingAbsolutePath };

const execFileAsync = promisify(execFile);

// Display modes are process-global Windows state. Serialize requests by the
// verified adapter/output identity before choosing the in-process or elevated
  // executor so two renderer actions cannot race the same DEVMODE
// transaction.
const displayApplyLocks = new Map();

async function withDisplayApplyLock(key, task) {
  const previous = displayApplyLocks.get(key) ?? Promise.resolve();
  let release;
  const turn = new Promise((resolve) => { release = resolve; });
  const queued = previous.then(() => turn);
  displayApplyLocks.set(key, queued);
  let timer;
  const ready = await Promise.race([
    previous.then(() => true),
    new Promise((resolve) => { timer = setTimeout(() => resolve(false), 10_000); }),
  ]);
  clearTimeout(timer);
  if (!ready) {
    // Cancel this queued apply before it reaches the head of the per-output
    // queue; an abandoned prior request must not cause a late hardware write.
    void previous.finally(() => {
      release();
      if (displayApplyLocks.get(key) === queued) displayApplyLocks.delete(key);
    });
    throw new Error('Display apply is busy; try again.');
  }
  try {
    return await task();
  } finally {
    release();
    if (displayApplyLocks.get(key) === queued) displayApplyLocks.delete(key);
  }
}

function validGpuUtilPct(value) {
  return Number.isFinite(value) && value >= 0 && value <= 100 ? value : null;
}

/**
 * Merge an Intel device sample with the OS GPU-utilization lane.
 *
 * The IGCL backend still supplies the normal device telemetry fields, but its
 * utilization field is not the Task Manager-aligned source. When the native
 * Windows lane has a routable adapter, it owns both public utilization aliases
 * even while its first sample is warming (in which case the honest result is
 * null, never the lower IGCL value).
 *
 * @param {object} extra fast OS/system sample
 * @param {object|null} sample device/IGCL sample
 * @param {object|null} gpuUtil Windows GPU-utilization result
 * @returns {object}
 */
export function mergeIntelTelemetryGpuUtil(extra = {}, sample = null, gpuUtil = null) {
  const merged = { ...(extra ?? {}), ...(sample ?? {}) };
  if (gpuUtil?.gpuUtilAuthoritative !== true) return merged;
  const pct = validGpuUtilPct(gpuUtil.gpuUtilPct);
  return {
    ...merged,
    gpuUtilPct: pct,
    utilPct: pct,
    gpuUtilSource: typeof gpuUtil.gpuUtilSource === 'string' ? gpuUtil.gpuUtilSource : null,
  };
}

/**
 * Compose one null/focus-unavailable lane sample: the OS/system stats plus the
 * vendor adapter readouts, using the SAME precedence as the synthetic lanes
 * (mergeSyntheticSample: OS utilization wins; a present vendor used-VRAM wins
 * with the OS fallback for gpuMemUsedBytes; the vendor fills temp/clock/power;
 * metadata never rides the sample).
 *
 * System RAM (memoryUsedBytes) belongs to the OS lane alone. It is re-pinned
 * AFTER the merge so a vendor used-VRAM reading can never be written into it:
 * an absent OS value stays absent instead of borrowing the GPU byte count.
 *
 * Pure: neither input is mutated. Never throws.
 * @param {object|null} extra the OS/system fast-lane sample
 * @param {object|null} vendorSample the vendor adapter sample
 * @returns {object}
 */
export function composeNullLaneSample(extra = {}, vendorSample = null) {
  const osSample = extra && typeof extra === 'object' ? extra : {};
  return {
    ...mergeSyntheticSample(osSample, vendorSample),
    memoryUsedBytes: osSample.memoryUsedBytes,
  };
}

function parseCsvLine(line) {
  const fields = [];
  let field = '';
  let quoted = false;
  for (let index = 0; index < line.length; index += 1) {
    const character = line[index];
    if (character === '"' && line[index + 1] === '"' && quoted) { field += '"'; index += 1; }
    else if (character === '"') quoted = !quoted;
    else if (character === ',' && !quoted) { fields.push(field); field = ''; }
    else field += character;
  }
  fields.push(field);
  return fields;
}

export function parseRecordingProcessList(output) {
  const names = String(output ?? '').split(/\r?\n/).map((line) => parseCsvLine(line.trim())[0]?.trim()).filter((name) => name && !/^INFO:/i.test(name));
  return [...new Set(names)].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' }));
}

/** Parse the newline-delimited live-main-window process names from PowerShell. */
export function parseRecordingWindowProcessList(output) {
  const names = String(output ?? '').split(/\r?\n/).map((line) => line.trim()).filter((name) => name && !/^INFO:/i.test(name));
  return [...new Set(names)].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' }));
}

function recordingStorageSnapshot(location) {
  let candidate = path.resolve(location);
  for (let attempt = 0; attempt < 64; attempt += 1) {
    try {
      const stats = fs.statfsSync(candidate);
      const blockSize = Number(stats.bsize);
      const freeBlocks = Number(stats.bavail);
      const totalBlocks = Number(stats.blocks);
      const toBytes = (blocks) => Number.isFinite(blocks) && Number.isFinite(blockSize) && blockSize > 0
        ? Math.max(0, Math.round(blocks * blockSize))
        : null;
      return { freeBytes: toBytes(freeBlocks), totalBytes: toBytes(totalBlocks) };
    } catch {
      const parent = path.dirname(candidate);
      if (parent === candidate) break;
      candidate = parent;
    }
  }
  return { freeBytes: null, totalBytes: null };
}

export async function listWindowsRecordingProcesses({ execFileImpl = execFileAsync, platform = process.platform } = {}) {
  if (platform !== 'win32') return [];
  const script = '$ErrorActionPreference = "SilentlyContinue"; Get-Process | Where-Object { $_.MainWindowHandle -ne 0 -and -not [string]::IsNullOrWhiteSpace($_.MainWindowTitle) } | ForEach-Object { "$($_.ProcessName).exe" }';
  const result = await execFileImpl('powershell.exe', ['-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', script], { windowsHide: true, maxBuffer: 1024 * 1024 });
  return parseRecordingWindowProcessList(result?.stdout ?? result);
}

function recordingPatch(patch) {
  if (!patch || typeof patch !== 'object' || Array.isArray(patch)) throw new Error('recording-settings-save: patch must be an object');
  for (const key of Object.keys(patch)) if (!RECORDING_PATCH_KEYS.has(key)) throw new Error(`recording-settings-save: unknown field '${key}'`);
  const out = { ...patch };
  if (patch.location !== undefined) out.location = recordingAbsolutePath(patch.location, 'location');
  if (patch.runtimePath !== undefined && patch.runtimePath !== '') out.runtimePath = recordingAbsolutePath(patch.runtimePath, 'runtimePath');
  if (patch.mode !== undefined && !RECORDING_MODES.includes(patch.mode)) throw new Error('recording-settings-save: invalid mode');
  if (patch.fps !== undefined && (!Number.isSafeInteger(patch.fps) || patch.fps < RECORDING_FPS_MIN || patch.fps > RECORDING_FPS_MAX)) throw new Error('recording-settings-save: invalid FPS');
  if (patch.resolution !== undefined && !RECORDING_RESOLUTIONS.some((item) => item.id === patch.resolution)) throw new Error('recording-settings-save: invalid resolution');
  if (patch.encoderId !== undefined && (typeof patch.encoderId !== 'string' || patch.encoderId.length > 128)) throw new Error('recording-settings-save: invalid encoder id');
  if (patch.bitrateKbps !== undefined && (typeof patch.bitrateKbps !== 'number' || !Number.isFinite(patch.bitrateKbps) || patch.bitrateKbps <= 0)) throw new Error('recording-settings-save: bitrate must be a positive number');
  if (patch.maxBitrateKbps !== undefined && (typeof patch.maxBitrateKbps !== 'number' || !Number.isFinite(patch.maxBitrateKbps) || patch.maxBitrateKbps <= 0)) throw new Error('recording-settings-save: maximum bitrate must be a positive number');
  if (patch.rateControl !== undefined && !['CBR', 'VBR', 'CQP', 'ICQ'].includes(patch.rateControl)) throw new Error('recording-settings-save: invalid rate control');
  if (patch.rateControlQuality !== undefined && (!Number.isSafeInteger(patch.rateControlQuality) || patch.rateControlQuality < 1 || patch.rateControlQuality > 63)) throw new Error('recording-settings-save: quality must be an integer from 1 to 63');
  if (patch.rateControl === 'ICQ' && patch.rateControlQuality !== undefined && patch.rateControlQuality > 51) throw new Error('recording-settings-save: ICQ quality must be an integer from 1 to 51');
  if (patch.keyframeIntervalSec !== undefined && patch.keyframeIntervalSec !== null && ![1, 2, 4, 6].includes(patch.keyframeIntervalSec)) throw new Error('recording-settings-save: invalid keyframe interval');
  if (patch.targetUsage !== undefined && patch.targetUsage !== null && !['quality', 'balanced', 'speed'].includes(patch.targetUsage)) throw new Error('recording-settings-save: invalid target usage');
  if (patch.bFrames !== undefined && patch.bFrames !== null && ![0, 1, 2, 3].includes(patch.bFrames)) throw new Error('recording-settings-save: invalid B-frames value');
  if (patch.captureColorMode !== undefined && !RECORDING_CAPTURE_COLOR_MODES.includes(patch.captureColorMode)) throw new Error('recording-settings-save: invalid capture color mode');
  if (patch.showCursor !== undefined && typeof patch.showCursor !== 'boolean') throw new Error('recording-settings-save: show cursor must be a boolean');
  if (patch.instantReplayAutoStart !== undefined && typeof patch.instantReplayAutoStart !== 'boolean') throw new Error('recording-settings-save: auto-start must be a boolean');
  if (patch.replayMarkersEnabled !== undefined && typeof patch.replayMarkersEnabled !== 'boolean') throw new Error('recording-settings-save: replay markers must be a boolean');
  if (patch.captureTarget !== undefined) {
    const target = patch.captureTarget;
    if (!target || typeof target !== 'object' || Array.isArray(target)) throw new Error('recording-settings-save: capture target must be an object');
    if (target.type !== undefined && !RECORDING_CAPTURE_TARGET_TYPES.includes(target.type)) throw new Error('recording-settings-save: invalid capture target type');
    if (target.displayId !== undefined && (typeof target.displayId !== 'string' || target.displayId.length > 128)) throw new Error('recording-settings-save: invalid display id');
    if (target.windowHandle !== undefined && (!Number.isSafeInteger(target.windowHandle) || target.windowHandle < 0 || target.windowHandle > 0xffffffff)) throw new Error('recording-settings-save: invalid window handle');
    if (target.processName !== undefined && (typeof target.processName !== 'string' || target.processName.length > 256)) throw new Error('recording-settings-save: invalid process name');
    if (target.executablePath !== undefined && (typeof target.executablePath !== 'string' || target.executablePath.length > 4096)) throw new Error('recording-settings-save: invalid executable path');
    if (target.windowTitle !== undefined && (typeof target.windowTitle !== 'string' || target.windowTitle.length > 512)) throw new Error('recording-settings-save: invalid window title');
    if (target.windowClass !== undefined && (typeof target.windowClass !== 'string' || target.windowClass.length > 256)) throw new Error('recording-settings-save: invalid window class');
  }
  if (patch.hotkeys !== undefined && (!patch.hotkeys || typeof patch.hotkeys !== 'object' || Array.isArray(patch.hotkeys))) throw new Error('recording-settings-save: hotkeys must be an object');
  if (patch.audio !== undefined) {
    if (!patch.audio || typeof patch.audio !== 'object' || Array.isArray(patch.audio)) throw new Error('recording-settings-save: audio must be an object');
    const audio = patch.audio;
    if (audio.sourceMode !== undefined && !RECORDING_AUDIO_SOURCE_MODES.includes(audio.sourceMode)) throw new Error('recording-settings-save: invalid audio source mode');
    if (audio.customProcesses !== undefined) validateRecordingProcessNames(audio.customProcesses);
    for (const [section, fields] of [['microphone', ['enabled', 'mono']], ['system', ['enabled']]]) {
      if (audio[section] === undefined) continue;
      if (!audio[section] || typeof audio[section] !== 'object' || Array.isArray(audio[section])) throw new Error(`recording-settings-save: ${section} must be an object`);
      for (const field of fields) if (audio[section][field] !== undefined && typeof audio[section][field] !== 'boolean') throw new Error(`recording-settings-save: ${section}.${field} must be boolean`);
      if (audio[section].deviceId !== undefined && (typeof audio[section].deviceId !== 'string' || audio[section].deviceId.length > 512)) throw new Error(`recording-settings-save: ${section}.deviceId is invalid`);
      if (audio[section].volume !== undefined && (typeof audio[section].volume !== 'number' || !Number.isFinite(audio[section].volume) || audio[section].volume < 0 || audio[section].volume > 1)) throw new Error(`recording-settings-save: ${section}.volume is invalid`);
    }
  }
  return out;
}

// M24 (Part B): the pushed post-apply read-back channel vocabulary (ipc-core
// owns the channel names; ipc.js's handler-loop wrap + tray-apply.js both
// send on them - tray-apply re-exports DEVICE_STATE_UPDATED_CHANNEL
// additively so its existing send site keeps working unchanged).
/** The pushed post-apply DEVICE read-back channel (main -> renderer;
 *  { deviceId, state } - the tray-apply + the ipc.js apply/reset wrap). */
export const DEVICE_STATE_UPDATED_CHANNEL = 'device:state-updated';
/** M24 (Part B): the pushed post-apply GRAPHICS read-back channel (main ->
 *  renderer; { deviceId, graphicsState } - the ipc.js graphics:apply wrap). */
export const GRAPHICS_STATE_UPDATED_CHANNEL = 'graphics:state-updated';
/** M99: main-process Ascent state push for the Recording page. */
export const RECORDING_STATE_CHANNEL = 'recording:state';
/** Normalized recording settings push shared by both renderer windows. */
export const RECORDING_SETTINGS_CHANNEL = 'recording:settings';
export const RECORDING_PILL_SETTINGS_CHANNEL = 'recording:pill-settings';
/** M101: main-process result push for global recording shortcuts. */
export const RECORDING_ACTION_CHANNEL = 'recording:action';
/** M31: explicit panel request and main-owned atomic selection push channels. */
export const DEVICE_SELECTION_REQUEST_CHANNEL = 'device-selection:request';
export const DEVICE_SELECTION_UPDATED_CHANNEL = 'device-selection:updated';
/** M3-C-E: keyed capability/state refresh after a Stock/Advanced write. */
export const OC_MODE_UPDATED_CHANNEL = 'oc-mode:updated';
/** Main-process screen sharpening runtime state for the Graphics card. */
export const POSTPROCESS_SHARPENING_STATUS_CHANNEL = 'postprocess-sharpening:status';

export function pushRecordingState({ getWindow, state, getHotkeyState = () => ({ registered: {}, conflicts: {}, error: null }) }) {
  const win = getWindow?.();
  if (!win || win.isDestroyed?.() || !win.webContents?.send) return false;
  win.webContents.send(RECORDING_STATE_CHANNEL, { ...state, hotkeys: getHotkeyState() });
  return true;
}

export function pushRecordingActionResult({ getWindow, result }) {
  const win = getWindow?.();
  if (!win || win.isDestroyed?.() || !win.webContents?.send) return false;
  win.webContents.send(RECORDING_ACTION_CHANNEL, result);
  return true;
}

const SCALAR_CONTROLS = new Set([
  'powerLimitW', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz', 'tempLimitC',
  'vramFreqOffsetGts', 'vramVoltOffsetV', 'fixedFanPct',
]);
const FAN_MODES = new Set(['auto', 'curve', 'fixed']);
// ctl_fan_speed_table_t.table size - must match pure/curve.ts MAX_CURVE_POINTS.
const MAX_CURVE_POINTS = 32;
// Reset read-back tolerance (canonical units; a reset must land on the
// capability default within this).
const RESET_VERIFY_EPS = 1e-6;
const RESET_VERIFY_ATTEMPTS = 5;
const RESET_VERIFY_INTERVAL_MS = 1500;
// M5: the RTSS overlay scale range (mirrored in pure/overlay.ts). The
// native provider has four integer font zoom levels, represented here as
// Quarter-size increments keep the existing persisted range compatible while
// exposing the full RTSS-style 0.5x..2x grid.
const OVERLAY_SCALE_MIN = 0.5;
const OVERLAY_SCALE_MAX = 2.0;
const OVERLAY_SCALE_STEP = 0.25;
// M17e (the user addition - the overlay polling-rate slider): the
// telemetry push cadence range (mirrored in profile-store.js +
// overlay-settings.ts; the telemetry-service default is 600 ms).
const OVERLAY_POLL_MS_MIN = 100;
const OVERLAY_POLL_MS_MAX = 2000;
// M8: the frame-limit clamp fallback (30-300-1-60 - the probe-recorded
// driver range; the fallback only applies when the device reports no range,
// so the clamp can never offer an un-appliable value).
const GRAPHICS_FRAME_LIMIT_FALLBACK = { min: 30, max: 300, step: 1, default: 60 };
const GRAPHICS_RTSS_FRAME_LIMIT_RANGE = RTSS_FRAME_LIMIT_RANGE;
const GRAPHICS_MEMORY_OVERRIDE_MIN = 13;
const GRAPHICS_MEMORY_OVERRIDE_MAX = 100;

/**
 * M8: validate a graphics-settings payload and return a clean copy - the
 * DEDICATED graphics validator (plan-review S1: the OC sanitizeSettings
 * keeps rejecting graphics keys - 3D features have no OC waiver and no
 * OC-mode gate, so they never ride the OC machinery). Throws on anything
 * illegal (unknown keys, bad options, malformed frameLimit). The frame-limit
 * value is CLAMPED to the driver-reported range (30-300-1-60 fallback) -
 * the FPS clamp: the renderer can never send an un-appliable value.
 * @param {unknown} payload
 * @param {{ min: number, max: number, step: number, default: number } | null} [range]
 * @returns {import('./backend/backend.interface.js').GraphicsSettings}
 */
export function sanitizeGraphicsSettings(payload, range = null) {
  if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) {
    throw new Error('graphics-settings payload must be a plain object');
  }
  /** @type {Record<string, unknown>} */
  const out = {};
  for (const [key, value] of Object.entries(payload)) {
    if (key === 'enduranceGaming') {
      if (!['off', 'on', 'auto'].includes(value)) throw new Error('enduranceGaming must be one of: off, on, auto');
      out[key] = value;
    } else if (key === 'enduranceGamingMode') {
      if (!['performance', 'balanced', 'battery'].includes(value)) throw new Error('enduranceGamingMode must be one of: performance, balanced, battery');
      out[key] = value;
    } else if (key === 'sharedMemoryOverride') {
      if (typeof value !== 'object' || value === null || Array.isArray(value)
        || typeof value.enabled !== 'boolean'
        || typeof value.percentage !== 'number'
        || !Number.isInteger(value.percentage)
        || value.percentage < GRAPHICS_MEMORY_OVERRIDE_MIN
        || value.percentage > GRAPHICS_MEMORY_OVERRIDE_MAX) {
        throw new Error(`sharedMemoryOverride must be { enabled: boolean, percentage: integer ${GRAPHICS_MEMORY_OVERRIDE_MIN}-${GRAPHICS_MEMORY_OVERRIDE_MAX} }`);
      }
      out[key] = { enabled: value.enabled, percentage: value.percentage };
    } else if (key === 'frameGenOverride') {
      if (!GRAPHICS_FRAME_GEN_OPTIONS.includes(value)) throw new Error(`frameGenOverride must be one of: ${GRAPHICS_FRAME_GEN_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'flipMode') {
      if (!GRAPHICS_FLIP_MODE_OPTIONS.includes(value)) throw new Error(`flipMode must be one of: ${GRAPHICS_FLIP_MODE_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'lowLatency') {
      if (!GRAPHICS_LOW_LATENCY_OPTIONS.includes(value)) throw new Error(`lowLatency must be one of: ${GRAPHICS_LOW_LATENCY_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'prebuiltShaderDownload') {
      if (typeof value !== 'boolean') throw new Error('prebuiltShaderDownload must be enabled or disabled');
      out[key] = value;
    } else if (key === 'sharpening') {
      if (typeof value !== 'object' || value === null || Array.isArray(value)
        || Object.keys(value).some((nestedKey) => nestedKey !== 'enabled' && nestedKey !== 'percentage')
        || typeof value.enabled !== 'boolean'
        || !Number.isInteger(value.percentage) || value.percentage < 0 || value.percentage > 100) {
        throw new Error('sharpening must be { enabled: boolean, percentage: integer 0-100 }');
      }
      out[key] = { enabled: value.enabled, percentage: value.percentage };
    } else if (key === 'frameLimit') {
      if (typeof value !== 'object' || value === null
        || typeof value.enabled !== 'boolean'
        || typeof value.value !== 'number' || !Number.isFinite(value.value)) {
        throw new Error('frameLimit must be { enabled: boolean, value: number }');
      }
      const r = range && Number.isFinite(range.min) && Number.isFinite(range.max) && range.max > range.min
        ? range
        : GRAPHICS_FRAME_LIMIT_FALLBACK;
      const snapped = r.step > 0 ? Math.round(value.value / r.step) * r.step : value.value;
      out[key] = { enabled: value.enabled, value: Math.min(r.max, Math.max(r.min, snapped)) };
    } else {
      throw new Error(`unknown graphics setting: ${key}`);
    }
  }
  return out;
}

/**
 * M10b: validate a display-settings payload and return a clean copy - the
 * DEDICATED display validator (plan-review S1, the graphics twin: the OC
 * sanitizeSettings keeps rejecting display keys - display settings have no
 * OC waiver and no OC-mode gate, so they never ride the OC machinery).
 * Throws on anything illegal (unknown keys, bad options, a malformed
 * wireFormat pair). The wire-format depth is validated against the
 * canonical BPC list (6/8/10/12 - the driver's bpc-flag bit values). The
 * per-display supported-list gating stays in the backend (the M10b-fix
 * lesson: no caps pre-gate - the driver's ACTUAL answer decides).
 * @param {unknown} payload
 * @returns {import('./backend/backend.interface.js').DisplaySettings}
 */
export function sanitizeDisplaySettings(payload) {
  if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) {
    throw new Error('display-settings payload must be a plain object');
  }
  /** @type {Record<string, unknown>} */
  const out = {};
  for (const [key, value] of Object.entries(payload)) {
    if (key === 'quantizationRange') {
      if (!DISPLAY_QUANTIZATION_OPTIONS.includes(value)) throw new Error(`quantizationRange must be one of: ${DISPLAY_QUANTIZATION_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'wireFormat') {
      if (typeof value !== 'object' || value === null || Array.isArray(value)
        || !DISPLAY_WIRE_FORMAT_OPTIONS.includes(value.model)
        || !DISPLAY_BPC_OPTIONS.includes(value.depth)) {
        throw new Error(`wireFormat must be { model: one of ${DISPLAY_WIRE_FORMAT_OPTIONS.join(', ')}, depth: one of ${DISPLAY_BPC_OPTIONS.join(', ')} }`);
      }
      out[key] = { model: value.model, depth: value.depth };
    } else if (key === 'scalingMode') {
      if (!DISPLAY_SCALING_MODE_OPTIONS.includes(value)) throw new Error(`scalingMode must be one of: ${DISPLAY_SCALING_MODE_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'displayScalingMethod') {
      if (!DISPLAY_SCALING_METHOD_OPTIONS.includes(value)) throw new Error(`displayScalingMethod must be one of: ${DISPLAY_SCALING_METHOD_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'scalingCustom') {
      if (typeof value !== 'object' || value === null || Array.isArray(value)
        || typeof value.x !== 'number' || !Number.isFinite(value.x) || value.x < 0 || value.x > 100
        || typeof value.y !== 'number' || !Number.isFinite(value.y) || value.y < 0 || value.y > 100
        || (value.hardwareModeSet !== undefined && typeof value.hardwareModeSet !== 'boolean')) {
        throw new Error('scalingCustom must be { x: 0..100, y: 0..100, hardwareModeSet?: boolean }');
      }
      out[key] = { x: value.x, y: value.y, ...(value.hardwareModeSet === undefined ? {} : { hardwareModeSet: value.hardwareModeSet }) };
    } else if (key === 'scalingMethod') {
      if (typeof value !== 'object' || value === null || Array.isArray(value)
        || typeof value.enabled !== 'boolean'
        || !['integer', 'nearest-neighbour'].includes(value.method)) {
        throw new Error('scalingMethod must be { enabled: boolean, method: integer|nearest-neighbour }');
      }
      out[key] = { enabled: value.enabled, method: value.method };
    } else if (key === 'vrrMode') {
      if (!['recommended', 'excellent', 'good', 'compatible', 'off', 'vesa', 'custom'].includes(value)) {
        throw new Error('vrrMode must be one of: recommended, excellent, good, compatible, off, vesa, custom');
      }
      out[key] = value;
    } else if (key === 'globalVrrMode') {
      if (!DISPLAY_GLOBAL_VRR_MODE_OPTIONS.includes(value)) throw new Error(`globalVrrMode must be one of: ${DISPLAY_GLOBAL_VRR_MODE_OPTIONS.join(', ')}`);
      out[key] = value;
    } else if (key === 'variableRefreshRate') {
      if (typeof value !== 'boolean') throw new Error('variableRefreshRate must be enabled or disabled');
      out[key] = value;
    } else if (['hue', 'saturation', 'brightness', 'contrast'].includes(key)) {
      if (typeof value !== 'number' || !Number.isFinite(value)) throw new Error(`${key} must be a finite number`);
      out[key] = value;
    } else if (key === 'replaceExistingColorSettings') {
      if (typeof value !== 'boolean') throw new Error('replaceExistingColorSettings must be a boolean');
      out[key] = value;
    } else {
      throw new Error(`unknown display setting: ${key}`);
    }
  }
  return out;
}

/**
 * M5: the hotkey letter must be EXACTLY one letter (CTRL + <letter> - the
 * rule: the letter is the only changeable part). Rejects with an
 * honest error - a multi-char or non-letter hotkey must never reach the
 * registration.
 * @param {unknown} v
 * @returns {string}
 */
export function validateOverlayHotkeyLetter(v) {
  if (typeof v !== 'string') {
    throw new Error('overlayHotkeyLetter must be a modifier and a letter, number, or function key');
  }
  if (v === 'None') return v;
  // Accept existing persisted letters as the historical Control+letter
  // chord, then validate the same grammar used by recording hotkeys.
  const source = /^[A-Za-z]$/.test(v) ? `Control+${v}` : v;
  const pieces = source.split('+');
  const key = pieces.pop();
  const modifiers = pieces.map((part) => part.toLowerCase());
  if (!key || !/^(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(key)
    || modifiers.length === 0
    || modifiers.some((part) => !['control', 'ctrl', 'alt', 'shift'].includes(part))
    || new Set(modifiers).size !== modifiers.length) {
    throw new Error('overlayHotkeyLetter must be a modifier chord such as Control+O or Alt+F9');
  }
  const canonicalModifiers = ['control', 'alt', 'shift'].filter((modifier) => modifiers.includes(modifier)
    || modifier === 'control' && modifiers.includes('ctrl'));
  return [...canonicalModifiers.map((part) => part === 'control' ? 'Control' : part[0].toUpperCase() + part.slice(1)), key.toUpperCase()].join('+');
}

/** Compare legacy single-letter settings and modern overlay accelerators. */
export function overlayHotkeysCollide(left, right) {
  const normalizedLeft = validateOverlayHotkeyLetter(left);
  const normalizedRight = validateOverlayHotkeyLetter(right);
  return normalizedLeft !== 'None' && normalizedRight !== 'None' && normalizedLeft === normalizedRight;
}

/** A Scale shortcut must include a modifier so it cannot fire while typing. */
export function validatePostprocessScaleHotkey(value) {
  const accelerator = validateOverlayHotkeyLetter(value);
  if (typeof value !== 'string' || !value.includes('+')) {
    throw new Error('postprocessScaleHotkey must include Ctrl, Alt, or Shift');
  }
  return accelerator;
}

/**
 * M5: the overlay corner must be one of the four positions (reject +
 * honest error - a garbage position must never reach the geometry code).
 * @param {unknown} v
 * @returns {string}
 */
export function validateOverlayPosition(v) {
  if (typeof v !== 'string' || !OVERLAY_POSITIONS.includes(v)) {
    throw new Error(`overlayPosition must be one of: ${OVERLAY_POSITIONS.join(', ')}`);
  }
  return v;
}

/**
 * M23: the ADVANCED overlay's anchored edge must be 'left' | 'right' (reject
 * + honest error - a garbage position must never reach the geometry code;
 * the renderer mirror is pure/overlay.ts, the store normalize is
 * profile-store.js - keep the three in lockstep).
 * @param {unknown} v
 * @returns {'left'|'right'}
 */
export function validateAdvancedOverlayPosition(v) {
  if (typeof v !== 'string' || (v !== 'left' && v !== 'right')) {
    throw new Error('advancedOverlayPosition must be one of: left, right');
  }
  return v;
}

/**
 * M5: clamp and snap the overlay scale to the RTSS quarter-size grid
 * represented by 0.5..2.0 (garbage degrades to the 1.0 default - the store
 * normalizes the same way).
 * @param {unknown} v
 * @returns {number}
 */
export function clampOverlayScale(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : 1.0;
  const clamped = Math.min(OVERLAY_SCALE_MAX, Math.max(OVERLAY_SCALE_MIN, n));
  return Math.round(clamped / OVERLAY_SCALE_STEP) * OVERLAY_SCALE_STEP;
}

/** The optional overlay renderer is deliberately additive: omitted/legacy
 * settings use RTSS, while the hook-free Arc Power Overlay is explicit. The
 * legacy persisted `capframex` id is accepted and canonicalized.
 */
export function validateOverlayRenderer(v) {
  const renderer = normalizeOverlayRenderer(v);
  if (renderer === null) {
    throw new Error(`overlayRenderer must be one of: ${OVERLAY_RENDERERS.join(', ')}`);
  }
  return renderer;
}

/**
 * M6: the overlay text color must be a 6-digit hex string (the
 * type=color input + the swatch presets always yield this shape; the
 * stock default is '#ffffff'). REJECTS with an honest error - a garbage
 * color must never reach the overlay renderer.
 * @param {unknown} v
 * @returns {string}
 */
export function validateOverlayColor(v) {
  if (typeof v !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(v)) {
    throw new Error('overlayColor must be a hex color like #ffffff');
  }
  return v;
}

/**
 * M7b: the overlay background box color must be a 6-digit hex string (the
 * same shape as overlayColor - the swatch presets + the type=color input;
 * the stock default is '#000000'). REJECTS with an honest error - a
 * garbage color must never reach the overlay renderer.
 * @param {unknown} v
 * @returns {string}
 */
export function validateOverlayBgColor(v) {
  if (typeof v !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(v)) {
    throw new Error('overlayBgColor must be a hex color like #000000');
  }
  return v;
}

/**
 * M24: the overlay THEME must be 'classic' | 'arc' (the validateOverlayColor
 * pattern - the Theme row's two buttons can only produce the two ids; a
 * garbage patch must never reach the overlay renderer). The persisted-name
 * 'overlayTheme' rides the settings patch; the pushed overlay payload
 * shortens to 'theme'.
 * @param {unknown} v
 * @returns {'classic'|'arc'}
 */
export function validateOverlayTheme(v) {
  if (typeof v !== 'string' || (v !== 'classic' && v !== 'arc')) {
    throw new Error('overlayTheme must be one of: classic, arc');
  }
  return v;
}

/** The shared display unit for every overlay temperature field. */
export function validateOverlayTemperatureUnit(v) {
  if (v !== 'C' && v !== 'F') {
    throw new Error('overlayTemperatureUnit must be one of: C, F');
  }
  return v;
}

/**
 * M7b: clamp the background box opacity to 0..1 (garbage degrades to the
 * 0.5 default - the same clamp semantics as the overlay scale; the slider
 * cannot produce an out-of-range value).
 * @param {unknown} v
 * @returns {number}
 */
export function clampOverlayBgOpacity(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : 0.5;
  return Math.min(1, Math.max(0, n));
}

/**
 * M17e (the user addition - the overlay polling-rate slider): clamp the
 * telemetry push cadence to the slider's 100-2000 ms range (garbage
 * degrades to the 600 ms shared default; the telemetry-service default; the
 * same clamp semantics as the scale; the slider cannot produce an
 * out-of-range value).
 * @param {unknown} v
 * @returns {number}
 */
export function clampOverlayPollMs(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : OVERLAY_POLL_MS_DEFAULT;
  return Math.min(OVERLAY_POLL_MS_MAX, Math.max(OVERLAY_POLL_MS_MIN, Math.round(n)));
}
/**
 * M35: normalize the persisted overlay GPU selection. Device keys are
 * durable PCI/BDF identities, never enumeration indexes. A missing or empty
 * list means the backward-compatible all-GPU default.
 * @param {unknown} v
 * @returns {string[]|null}
 */
export function normalizeOverlayDeviceKeys(v) {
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


/**
 * M6: normalize a raw overlayStats patch value - an array of KNOWN stat
 * ids, deduped (order preserved); unknown ids are DROPPED, absent/garbage
 * degrades to the DEFAULT set (M17g: the user's 11 ON / the others OFF -
 * the M6 full-set default FLIPS; the same default the store carries).
 * Never rejects - the
 * tickboxes can only produce known ids, and a partial garbage value must
 * not fail the whole save.
 * M16 (B1): the SAVE-path normalize is deliberately FILTER-ONLY - the
 * one-time upgrade of PERSISTED pre-M16 lists (gaining 'gpu-voltage' +
 * 'gpu-vram-temp') runs in the store's v2 -> v3 schema migration. A union
 * here would re-add a stat the user just unchecked on the very save that
 * was supposed to persist the uncheck.
 * @param {unknown} v
 * @returns {string[]}
 */
export function normalizeOverlayStats(v) {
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
 * @param {unknown} v
 * @returns {number}
 */
export function assertValidDeviceId(v) {
  if (!Number.isInteger(v) || v < 0) {
    throw new Error(`invalid device id: ${JSON.stringify(v)}`);
  }
  return v;
}

/**
 * Validate an apply-settings payload and return a clean copy. Throws on
 * anything that is not a legal Settings object (unknown keys, NaN,
 * malformed arrays/objects).
 * @param {unknown} payload
 * @returns {import('./backend/backend.interface.js').Settings}
 */
export function sanitizeSettings(payload) {
  if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) {
    throw new Error('apply-settings payload must be a plain object');
  }
  /** @type {Record<string, unknown>} */
  const out = {};
  for (const [key, value] of Object.entries(payload)) {
    if (!CONTROLS.includes(key)) throw new Error(`unknown control: ${key}`);
    if (SCALAR_CONTROLS.has(key)) {
      if (typeof value !== 'number' || !Number.isFinite(value)) {
        throw new Error(`${key} must be a finite number`);
      }
      out[key] = value;
    } else if (key === 'fanMode') {
      if (!FAN_MODES.has(value)) throw new Error(`fanMode must be one of: auto, curve, fixed`);
      out[key] = value;
    } else if (key === 'gpuLock') {
      if (typeof value !== 'object' || value === null
        || !Number.isFinite(value.voltageV) || !Number.isFinite(value.freqMhz)) {
        throw new Error('gpuLock must be { voltageV: number, freqMhz: number }');
      }
      out[key] = { voltageV: value.voltageV, freqMhz: value.freqMhz };
    } else if (key === 'vfCurveResetToDefault') {
      if (value !== true) throw new Error('vfCurveResetToDefault must be true');
      out[key] = true;
    } else if (key === 'vfCurveProfileStock') {
      if (value !== true) throw new Error('vfCurveProfileStock must be true');
      out[key] = true;
    } else if (key === 'vfCurveAdaptiveNormalization' || key === 'vfCurveStrictNormalization' || key === 'vfCurveRestoreWrite') {
      if (value !== true) throw new Error(`${key} must be true`);
      out[key] = true;
    } else if (key === 'vfCurve' || key === 'vfCurveBaseline' || key === 'vfCurveStockReference' || key === 'fanCurve') {
      if (!Array.isArray(value) || value.length < 1 || value.length > MAX_CURVE_POINTS) {
        throw new Error(`${key} must be a non-empty array of at most ${MAX_CURVE_POINTS} points`);
      }
      const fields = key !== 'fanCurve' ? ['voltageV', 'freqMhz'] : ['t', 'speedPct'];
      out[key] = value.map((pt) => {
        if (typeof pt !== 'object' || pt === null || fields.some((f) => !Number.isFinite(pt[f]))) {
          throw new Error(`${key} points must be objects with finite ${fields.join(', ')}`);
        }
        /** @type {Record<string, number>} */
        const clean = {};
        for (const f of fields) clean[f] = pt[f];
        return clean;
      });
    }
  }
  const refs = ['vfCurveBaseline', 'vfCurveStockReference'].filter((key) => key in out);
  if (refs.length > 1 || (refs.length && (!Array.isArray(out.vfCurve) || out.vfCurveResetToDefault === true))) throw new Error('VF references require vfCurve and cannot be combined with each other or reset intent');
  for (const key of refs) {
    const points = out[key];
    if (points.length < 2 || points.length !== out.vfCurve.length
      || !points.every((p, i) => p.voltageV > 0 && p.freqMhz >= 0 && (i === 0 || (p.voltageV > points[i - 1].voltageV && p.freqMhz >= points[i - 1].freqMhz)))) throw new Error('Invalid VF reference shape');
  }
  if (out.vfCurveResetToDefault === true && !Array.isArray(out.vfCurve)) {
    throw new Error('vfCurveResetToDefault requires vfCurve');
  }
  if (out.vfCurveAdaptiveNormalization === true && !Array.isArray(out.vfCurve)) {
    throw new Error('vfCurveAdaptiveNormalization requires vfCurve');
  }
  if (out.vfCurveAdaptiveNormalization === true && out.vfCurveResetToDefault === true) {
    throw new Error('vfCurveAdaptiveNormalization cannot be combined with reset intent');
  }
  if (out.vfCurveStrictNormalization === true && !Array.isArray(out.vfCurve)) {
    throw new Error('vfCurveStrictNormalization requires vfCurve');
  }
  if (out.vfCurveStrictNormalization === true && out.vfCurveResetToDefault === true) {
    throw new Error('vfCurveStrictNormalization cannot be combined with reset intent');
  }
  if (out.vfCurveStrictNormalization === true && out.vfCurveAdaptiveNormalization === true) {
    throw new Error('vfCurveStrictNormalization cannot be combined with vfCurveAdaptiveNormalization');
  }
  // Restore context (UD1): trusted only in the exact validated restore
  // shape -- vfCurve plus optional vfCurveBaseline and the marker,
  // nothing else. A manual batch, profile, reset, or mode-flag payload
  // carrying the marker fails closed here so it can never bypass the
  // manual bracket-safety verdict through the restore verdict.
  if (out.vfCurveRestoreWrite === true) {
    const allowed = new Set(['vfCurve', 'vfCurveBaseline', 'vfCurveRestoreWrite']);
    if (!Array.isArray(out.vfCurve) || !Object.keys(out).every((key) => allowed.has(key))) {
      throw new Error('vfCurveRestoreWrite requires the exact validated restore shape');
    }
  }
  if (out.vfCurveProfileStock === true
    && (Array.isArray(out.vfCurve) || refs.length > 0 || out.vfCurveResetToDefault === true)) {
    throw new Error('vfCurveProfileStock cannot include explicit VF curve points or reference metadata');
  }
  if (out.vfCurveProfileStock === true
    && ((typeof out.gpuFreqOffsetMhz === 'number' && out.gpuFreqOffsetMhz !== 0)
      || (typeof out.gpuVoltOffsetV === 'number' && out.gpuVoltOffsetV !== 0))) {
    throw new Error('vfCurveProfileStock cannot be combined with nonzero core offsets');
  }
  return out;
}

// Session/restore markers a persisted profile must never carry: a manual
// mode flag or the restore marker re-entering a later profile apply would
// bypass bracket safety. Shared by profiles-save, profiles-update-settings
// and profiles-import so every persistence path enforces the same shape.
const PROFILE_SESSION_MARKER_KEYS = [
  'vfCurveAdaptiveNormalization', 'vfCurveStrictNormalization', 'vfCurveRestoreWrite',
  'vfCurveSearchAdmission', 'vfCurveAutoTuned',
];

/**
 * Sanitize profile tuning settings for persistence: strip the session
 * markers, then run the full apply-settings validator (unknown or malformed
 * controls throw). Import callers catch the throw per profile and report it
 * instead of persisting a partially understood settings object.
 * @param {unknown} settings
 * @returns {import('./backend/backend.interface.js').Settings}
 */
export function sanitizeProfileSettingsForPersist(settings) {
  if (typeof settings !== 'object' || settings === null || Array.isArray(settings)) {
    throw new Error('apply-settings payload must be a plain object');
  }
  const stripped = { ...settings };
  for (const key of PROFILE_SESSION_MARKER_KEYS) delete stripped[key];
  return sanitizeSettings(stripped);
}

function validateProfileUpdateFanTuple(settings, previous) {
  // An editor may preserve an incompatible legacy group, but may not create
  // or alter one. The store still compares the complete snapshot atomically.
  if (previous && typeof previous === 'object' && !Array.isArray(previous)
    && ['fanMode', 'fanCurve', 'fixedFanPct'].every((key) =>
      Object.hasOwn(settings, key) === Object.hasOwn(previous, key)
      && isDeepStrictEqual(settings[key], previous[key]))) return;
  const hasCurve = Object.hasOwn(settings, 'fanCurve');
  const hasFixedSpeed = Object.hasOwn(settings, 'fixedFanPct');
  if (settings.fanMode === 'auto' && (hasCurve || hasFixedSpeed)) {
    throw new Error('Auto fan mode cannot include a custom fan curve/table or fixed fan speed.');
  }
  if (settings.fanMode === 'curve') {
    if (!hasCurve) throw new Error('Curve fan mode requires a custom fan curve/table.');
    if (hasFixedSpeed) throw new Error('Curve fan mode cannot include a fixed fan speed.');
  }
  if (settings.fanMode === 'fixed') {
    if (!hasFixedSpeed) throw new Error('Fixed fan mode requires a fixed fan speed.');
    if (hasCurve) throw new Error('Fixed fan mode cannot include a custom fan curve/table.');
  }
  if (settings.fanMode === undefined && hasCurve && hasFixedSpeed) {
    throw new Error('A fan curve/table and fixed fan speed cannot be combined without a matching mode.');
  }
}

/**
 * Re-clamp scalar settings against the device capability ranges (snap to
 * the capability step). Non-scalar controls pass through - the backend
 * gates them itself; gpuLock is clamped to the documented lock bounds
 * (clampGpuLock) so an extreme pair never reaches the driver.
 * @param {import('./backend/backend.interface.js').Settings} settings
 * @param {Record<string, { min: number, max: number, step: number, default: number, units: string }>} ranges
 * @returns {import('./backend/backend.interface.js').Settings}
 */
export function clampSettings(settings, ranges) {
  const out = { ...settings };
  for (const key of Object.keys(out)) {
    const rawRange = ranges[key];
    // M26: the working Alchemist Sysman writer supports the negative
    // half-plane even when the current IGCL capability snapshot reports a
    // non-negative or narrower floor. Keep every pre-clamp boundary
    // (interactive, worker, and profile/boot) aligned with the UI's -200 mV
    // contract. Battlemage percent-unit voltage is intentionally untouched.
    const range = key === 'gpuVoltOffsetV' && rawRange?.units === 'V'
      ? { ...rawRange, min: ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V }
      : rawRange;
    if (range && SCALAR_CONTROLS.has(key) && typeof out[key] === 'number') {
      out[key] = clampAndSnap(out[key], range);
    }
  }
  if (out.gpuLock) out.gpuLock = clampGpuLock(out.gpuLock);
  return out;
}

/**
 * Boot-time waiver seeding (F1): restore a persisted acceptance (settings.json
 * written by waiver-accept) into the backend's IN-MEMORY flag WITHOUT calling
 * the driver - ctlOverclockWaiverSet must only run on explicit user
 * acceptance, so this never implicitly accepts. A store read failure degrades
 * to not-accepted (the waiver dialog re-shows on the next apply - safe).
 * Call once after backend.init() before the renderer boots.
 * @param {import('./backend/backend.interface.js').IOCBackend} backend
 * @param {import('./store/profile-store.js').ProfileStore} store
 */
export async function seedWaiverState(backend, store) {
  const devices = await backend.listDevices();
  let accepted = false;
  try {
    accepted = (await store.loadSettings()).waiverAccepted === true;
  } catch {
    // degraded: treat as not accepted - never a false "accepted"
  }
  for (const device of devices) {
    await backend.restoreWaiverState(device.id, accepted);
  }
}

/**
 * M17d (Run E): the once-per-driver-version gate for probeWaiverState. The
 * elevated boot probe is a driver round trip (caps + settings + a
 * value-neutral PL write) that exists to catch a waiver the DRIVER lost
 * (reinstall / IGS reset - both tied to the driver version). After the
 * FIRST boot on a given driver version the probe has verified the store -
 * re-running it on every boot is redundant. The gate: the persisted
 * `waiverProbedDriverVersion` (settings.json) vs the CURRENT driver version
 * (backend.health - the IGCL raw version, stable per driver, changes on a
 * driver update). A mismatch (absent / unknown / changed) means the probe is
 * DUE; an unknown current version never skips (the safe side - an
 * unverifiable state re-probes).
 * @param {import('./backend/backend.interface.js').IOCBackend} backend
 * @param {import('./store/profile-store.js').ProfileStore} store
 * @returns {Promise<{ due: boolean, key: string | null }>}
 */
export async function waiverProbeDue(backend, store) {
  let current = null;
  try {
    const h = await backend.health();
    current = h && typeof h.driverVersion === 'string' && h.driverVersion ? h.driverVersion : null;
  } catch {
    current = null;
  }
  if (current === null) {
    // the driver version is unreadable - never skip the probe on an unknown
    return { due: true, key: null };
  }
  let persisted = null;
  try {
    const s = await store.loadSettings();
    persisted = typeof s.waiverProbedDriverVersion === 'string' ? s.waiverProbedDriverVersion : null;
  } catch {
    persisted = null;
  }
  return { due: persisted !== current, key: current };
}

/**
 * M4-D: boot-time driver-truth probe for the REAL path. A persisted
 * `waiverAccepted: true` can be STALE - the driver-side waiver
 * (ctlOverclockWaiverSet) can be lost (reinstall, IGS reset) while
 * settings.json still says accepted. IGCL exposes no waiver getter, so the
 * only honest check is a write: apply the device's CURRENT power limit (a
 * no-op value write) and read the outcome.
 *
 * M4-D (PERMANENT acceptance): when the driver answers waiver-not-set
 * while the persisted acceptance is TRUE, the elevated boot probe now
 * RESTORES the driver waiver (backend.setWaiverAccepted) instead of
 * clearing the store - the persisted acceptance is the user's permanent
 * consent, it stands until the user revokes it, and the store is never
 * flipped to false on a driver refusal (persistWaiverLost is REMOVED). The
 * probe writes nothing else. When the store says unaccepted, the behavior
 * is unchanged (the in-memory flag + store are cleared to false so the
 * classic Accept dialog shows).
 *
 * The write is value-neutral (current value -> current value) and only
 * ever surfaces the waiver truth. Call AFTER seedWaiverState, before the
 * renderer boots.
 *
 * @param {import('./backend/backend.interface.js').IOCBackend} backend
 * @param {import('./store/profile-store.js').ProfileStore} store
 */
export async function probeWaiverState(backend, store) {
  const devices = await backend.listDevices();
  for (const device of devices) {
    const caps = await backend.getCapabilities(device.id);
    if (!caps?.ranges?.powerLimitW) continue; // no probe control on this device
    const state = await backend.getCurrentSettings(device.id);
    if (typeof state?.powerLimitW !== 'number') continue;
    // Backends return the apply result directly ({ ok, perControl }).
    const out = await backend.applySettings(device.id, { powerLimitW: state.powerLimitW });
    const per = out?.perControl?.powerLimitW;
    if (per?.ok === false && per.errorCode === 'waiver-not-set') {
      let persistedAccepted = false;
      try {
        persistedAccepted = (await store.loadSettings()).waiverAccepted === true;
      } catch {
        // degraded: treat as unaccepted - never restore on an unknown store
      }
      if (persistedAccepted) {
        // M4-D: the consent stands - RESTORE the driver waiver (elevated
        // boot probe). setWaiverAccepted also re-sets the in-memory flag.
        await backend.setWaiverAccepted(device.id);
      } else {
        // Unaccepted store: unchanged M4-B behavior - clear the in-memory
        // flag AND the persisted store so the boot prompt shows the classic
        // Accept dialog.
        await backend.restoreWaiverState(device.id, false);
        const settings = await store.loadSettings();
        if (typeof store.patchSettings === 'function') {
          await store.patchSettings({ waiverAccepted: false });
        } else {
          await store.saveSettings({ ...settings, waiverAccepted: false });
        }
      }
    }
  }
}

/**
 * M3-C review F3: seed the backend's OC mode from the persisted settings
 * (settings.json via the store). Must run BEFORE the window/IPC exist - the
 * renderer's FIRST getCapabilities must already see the right range set (a
 * persisted-advanced session must never render 252 W / 90 C sliders until a
 * later self-heal). setOcMode is an in-memory caps-cache invalidation, safe
 * before init(). Returns the seeded mode, or null when the store read fails
 * (degraded: the backend keeps its construction default - bootBackend's own
 * seeding runs again later, and the mode toggle re-seeds on demand).
 * @param {import('./backend/backend.interface.js').IOCBackend} backend
 * @param {import('./store/profile-store.js').ProfileStore} store
 * @returns {Promise<'stock'|'advanced'|null>}
 */
export async function seedOcMode(backend, store, { waitForIdentity, resolvePnpAliases = false, getPnpLocationSnapshot = readWindowsPnpLocationSnapshot } = {}) {
  try {
    let s = await store.loadSettings();
    if (typeof backend.setOcMode === 'function') await backend.setOcMode(s.ocMode);
    let devices = [];
    // M157: restore keyed modes after the adapter inventory is available.
    // The scalar remains the backwards-compatible fallback for old settings
    // files and for the short pre-inventory seed.
    if (s.ocModes && typeof s.ocModes === 'object' && typeof backend.listDevices === 'function') {
      try {
        devices = await backend.listDevices();
        const collectAliases = (rows) => {
          const counts = new Map();
          for (const device of rows) {
            const aliases = new Set([device?.deviceKey, ...(Array.isArray(device?.deviceKeys) ? device.deviceKeys : [])]
              .filter((key) => typeof key === 'string' && key.length > 0));
            for (const key of aliases) {
              counts.set(key, (counts.get(key) ?? 0) + 1);
            }
          }
          return { counts };
        };
        const isWritableIdentity = (device) => device?.identityAmbiguous !== true
          && device?.synthetic !== true && device?.backendKind !== 'os'
          && Number.isInteger(device?.id) && typeof device?.deviceKey === 'string' && device.deviceKey.length > 0;
        // The packaged raw --boot-apply backend exposes PCI/BDF identities,
        // while settings from the window inventory may be keyed by PNP.
        // Reconcile those keys in memory only through the exact live Windows
        // PNP-instance-to-BDF bridge.
        const pnpAliasesById = new Map();
        const ambiguousPnpById = new Map();
        const reconcilePnpAliases = async () => {
          pnpAliasesById.clear();
          ambiguousPnpById.clear();
          if (!resolvePnpAliases) return;
          const snapshot = await getPnpLocationSnapshot();
          for (const [key, mode] of Object.entries(s.ocModes)) {
            if (!OC_MODES.includes(mode)) continue;
            if (!pnpParts(key)) continue;
            const { device: mappedDevice, ambiguousDevices } = resolvePnpDeviceByLiveLocation(key, devices, snapshot);
            if (mappedDevice && isWritableIdentity(mappedDevice)) {
              pnpAliasesById.set(mappedDevice.id, [...(pnpAliasesById.get(mappedDevice.id) ?? []), key]);
            } else {
              for (const device of ambiguousDevices.filter(isWritableIdentity)) {
                ambiguousPnpById.set(device.id, [...(ambiguousPnpById.get(device.id) ?? []), key]);
              }
            }
          }
        };
        await reconcilePnpAliases();
        const missingAliases = Object.entries(s.ocModes)
          .filter(([key, mode]) => {
            if (!OC_MODES.includes(mode)) return false;
            if (resolvePnpAliases && pnpParts(key)) return false;
            const matches = devices.filter((device) => device?.deviceKey === key || device?.deviceKeys?.includes?.(key));
            return matches.length !== 1 || !isWritableIdentity(matches[0]);
          })
          .map(([key]) => key);
        if (missingAliases.length > 0 && typeof waitForIdentity === 'function') {
          // The caller supplies a bounded, awaited startup barrier. No retry
          // timer is detached from this call, so no stale seed can outlive it.
          await waitForIdentity(missingAliases);
          s = await store.loadSettings();
          devices = await backend.listDevices();
          if (typeof backend.setOcMode === 'function') await backend.setOcMode(s.ocMode);
          await reconcilePnpAliases();
        }
        const { counts } = collectAliases(devices);
        for (const device of devices) {
          if (device?.identityAmbiguous === true || device?.synthetic === true || device?.backendKind === 'os') continue;
          const allAliases = new Set([device?.deviceKey, ...(Array.isArray(device?.deviceKeys) ? device.deviceKeys : []), ...(pnpAliasesById.get(device.id) ?? [])]
            .filter((key) => typeof key === 'string' && key.length > 0));
          const ambiguousSavedAlias = (ambiguousPnpById.get(device.id)?.length ?? 0) > 0
            || [...allAliases].some((key) => !pnpAliasesById.get(device.id)?.includes(key)
              && counts.get(key) !== 1 && OC_MODES.includes(s.ocModes[key]));
          const aliases = [...allAliases].filter((key) => counts.get(key) === 1 || pnpAliasesById.get(device.id)?.includes(key));
          const modes = [...new Set(aliases.map((key) => s.ocModes[key]).filter((mode) => OC_MODES.includes(mode)))];
          // Conflicting or ambiguous saved aliases must fail closed to Stock;
          // otherwise the legacy scalar could silently leave this row Advanced.
          if (ambiguousSavedAlias || modes.length > 1) await backend.setOcMode('stock', device.id);
          else if (modes.length === 1) await backend.setOcMode(modes[0], device.id);
        }
      } catch {
        // The pre-window call can occur before backend enumeration. The
        // post-init boot call repeats this keyed restore.
      }
    }
    return s.ocMode;
  } catch {
    return null;
  }
}

/**
 * Channels that take no payload must never receive one (the preload only
 * calls them bare, but the whitelist is the enforcement point).
 */
export function assertNoPayload(args, channel) {
  if (args.length > 0) {
    throw new Error(`${channel} takes no payload`);
  }
}

/**
 * Native `device_selection::exact_canonical_target`: the applied adapter must
 * still be uniquely identified by its own canonical key, not by an alias or a
 * colliding identity token. Mirrored here so the compatibility host refuses
 * exactly what the shipped host refuses.
 */
function exactCanonicalDeviceTarget(devices, deviceId, deviceKey) {
  if (typeof deviceKey !== 'string' || deviceKey.trim().length === 0) return false;
  const rows = Array.isArray(devices) ? devices : [];
  const matches = rows
    .map((row, index) => ({ row, index }))
    .filter(({ row }) => row?.id === deviceId);
  if (matches.length !== 1) return false;
  const [{ row, index }] = matches;
  if (row?.deviceKey !== deviceKey) return false;
  return !ambiguousDeviceIndices(rows).has(index);
}

function deviceIdentityTokens(device) {
  const stable = typeof device?.deviceKey === 'string' && device.deviceKey.length > 0
    ? device.deviceKey
    : deviceHardwareKey(device);
  const tokens = [stable];
  if (Array.isArray(device?.deviceKeys)) {
    for (const key of device.deviceKeys) {
      if (typeof key === 'string' && key.length > 0) tokens.push(key);
    }
  }
  return [...new Set(tokens)];
}

function ambiguousDeviceIndices(rows) {
  const owners = new Map();
  rows.forEach((device, index) => {
    for (const token of deviceIdentityTokens(device)) {
      if (!owners.has(token)) owners.set(token, new Set());
      owners.get(token).add(index);
    }
  });
  const result = new Set();
  rows.forEach((device, index) => {
    if (device?.identityAmbiguous === true) result.add(index);
  });
  for (const indexes of owners.values()) {
    if (indexes.size > 1) for (const index of indexes) result.add(index);
  }
  return result;
}

/**
 * Native parity for the snapshot activation's alias canonicalisation: a profile
 * saved under an older PNP identity keeps that alias in its stored row, while
 * the renderer requests activation with the adapter's resolved canonical key.
 * When `deviceKey` is that adapter's unique canonical key and `storedKey` is
 * one of the same adapter's retained aliases, the stored key canonicalises to
 * `deviceKey` and the activation proceeds. Every other mismatch stays null, so
 * the caller keeps its existing refusal.
 */
function canonicalSnapshotProfileKey(devices, deviceId, deviceKey, storedKey) {
  if (typeof storedKey !== 'string' || storedKey.length === 0) return null;
  if (storedKey === deviceKey) return deviceKey;
  if (!exactCanonicalDeviceTarget(devices, deviceId, deviceKey)) return null;
  const rows = Array.isArray(devices) ? devices : [];
  const target = rows.find((row) => row?.id === deviceId);
  return target && deviceIdentityTokens(target).includes(storedKey) ? deviceKey : null;
}

function finiteSessionNumber(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function finiteSessionCount(value) {
  const number = finiteSessionNumber(value);
  return number === null || number < 0 ? 0 : Math.floor(number);
}

function normalizeSessionMetric(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    return { count: 0, min: null, mean: null, max: null };
  }
  const count = finiteSessionCount(value.count);
  if (count === 0) return { count: 0, min: null, mean: null, max: null };
  return {
    count,
    min: finiteSessionNumber(value.min),
    mean: finiteSessionNumber(value.mean),
    max: finiteSessionNumber(value.max),
  };
}

function normalizeSessionRow(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  if (typeof value.id !== 'string' || value.id.length === 0 || value.id.length > 128) return null;
  if (typeof value.catalogPath !== 'string' || value.catalogPath.length === 0) return null;
  const endMs = finiteSessionNumber(value.endMs);
  const durationMs = finiteSessionNumber(value.durationMs);
  if (endMs === null || endMs < 0 || durationMs === null || durationMs <= 0) return null;
  return {
    id: value.id,
    catalogPath: value.catalogPath,
    endMs,
    durationMs,
    focusMs: finiteSessionNumber(value.focusMs),
    fpsSampleCount: finiteSessionCount(value.fpsSampleCount),
    sampledMeanFps: finiteSessionNumber(value.sampledMeanFps),
    deviceKey: typeof value.deviceKey === 'string' ? value.deviceKey : null,
    sampledMinFps: finiteSessionNumber(value.sampledMinFps),
    sampledMaxFps: finiteSessionNumber(value.sampledMaxFps),
    sampledLow1Pct: finiteSessionNumber(value.sampledLow1Pct),
    gpuTempC: normalizeSessionMetric(value.gpuTempC),
    powerW: normalizeSessionMetric(value.powerW),
    gpuUtilPct: normalizeSessionMetric(value.gpuUtilPct),
    vramPeakBytes: finiteSessionNumber(value.vramPeakBytes),
    vramTotalBytes: finiteSessionNumber(value.vramTotalBytes),
  };
}

// Read-only view of the native per-game session sidecar. A missing file,
// corrupt JSON or an unexpected schema is an honest empty result; the
// Electron fallback never writes this file.
async function readGameSessions(dir) {
  if (typeof dir !== 'string' || dir.length === 0) return [];
  try {
    const text = await fs.promises.readFile(path.join(dir, 'game-sessions.json'), 'utf8');
    const document = JSON.parse(text.replace(/^\uFEFF/, ''));
    if (!document || typeof document !== 'object' || document.schemaVersion !== 1 || !Array.isArray(document.sessions)) return [];
    return document.sessions.map(normalizeSessionRow).filter(Boolean);
  } catch {
    return [];
  }
}

function validateIntelDriverDownloadIdentity(kind, version, channel) {
  if (kind !== 'arc' && kind !== 'pro') throw new Error(`${channel}: invalid kind`);
  if (typeof version !== 'string' || !/^\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5}$/.test(version)) {
    throw new Error(`${channel}: invalid version`);
  }
}

/**
 * M151: classify an adapter for the startup focus preference. Explicit IGCL
 * integrated metadata is authoritative; synthetic OS-only rows may not carry
 * that bit, so their conservative name classification remains available.
 * This is a preference only - it never authorizes a write or replaces the
 * stable physical identity checks used by routing.
 */
function isIntegratedFocusDevice(device) {
  if (device?.integrated === true) return true;
  if (device?.synthetic !== true && device?.integrated === false) return false;
  const name = String(device?.name ?? '');
  if (isIntegratedStyleDevice(device)) return true;
  return /\b(?:igpu|integrated)\b/i.test(name)
    || /\b(?:amd\s+)?radeon(?:\s*\([^)]*\))?\s+graphics\b/i.test(name)
    || /\b(?:radeon|vega)(?:\s*\([^)]*\))?\s+\d{3,4}m\b/i.test(name);
}

function automaticIdentityOf(device) {
  return typeof device?.deviceKey === 'string' && device.deviceKey.length > 0
    ? device.deviceKey
    : deviceHardwareKey(device);
}

function uniqueAutomaticDevices(devices) {
  const counts = new Map();
  for (const device of devices) {
    const identity = automaticIdentityOf(device);
    counts.set(identity, (counts.get(identity) ?? 0) + 1);
  }
  return devices.filter((device) => device?.identityAmbiguous !== true
    && counts.get(automaticIdentityOf(device)) === 1);
}

/**
 * M151: choose the generic startup focus target. A discrete adapter is always
 * preferred when one exists; among discrete adapters, one with at least one
 * active display output wins. If no discrete adapter exists, the same active
 * output preference is used across the remaining adapters. Durable identity
 * is the deterministic tie-breaker, with the session id used only when two
 * rows expose the same identity.
 *
 * The display API is best-effort and read-only. Unsupported vendor backends,
 * missing symbols, and transient output failures simply fall back to the
 * discrete-first choice. No GPU model or vendor is hardcoded here.
 */
export async function resolvePreferredDevice(backend, devices = null) {
  const rows = Array.isArray(devices)
    ? devices
    : typeof backend?.listDevices === 'function' ? await backend.listDevices() : [];
  if (rows.length === 0) return null;

  const known = uniqueAutomaticDevices(rows);
  const allDiscrete = rows.filter((device) => !isIntegratedFocusDevice(device));
  const discrete = uniqueAutomaticDevices(allDiscrete);
  // An ambiguous dGPU must never cause an iGPU to be selected by ordinal.
  // If every dGPU is ambiguous, there is no safe automatic focus target.
  const candidates = allDiscrete.length > 0 ? discrete : known;
  if (candidates.length === 0) return null;
  const activeIds = new Set();
  if (typeof backend?.getDisplaySettings === 'function') {
    await Promise.all(candidates.map(async (device) => {
      if (device?.displayActive === true || device?.osController?.displayActive === true) {
        activeIds.add(device.id);
        return;
      }
      try {
        const state = await backend.getDisplaySettings(device.id);
        const displays = Array.isArray(state?.displays) ? state.displays : [];
        if (displays.some((display) => display?.flags?.active === true)) activeIds.add(device.id);
      } catch {
        // An unsupported or transient display read must not block startup.
      }
    }));
  }

  return candidates
    .map((device, index) => ({ device, index }))
    .sort((a, b) => {
      const activeDiff = Number(activeIds.has(b.device.id)) - Number(activeIds.has(a.device.id));
      if (activeDiff !== 0) return activeDiff;
      const keyA = typeof a.device.deviceKey === 'string' && a.device.deviceKey.length > 0
        ? a.device.deviceKey : deviceHardwareKey(a.device);
      const keyB = typeof b.device.deviceKey === 'string' && b.device.deviceKey.length > 0
        ? b.device.deviceKey : deviceHardwareKey(b.device);
      const keyDiff = keyA.localeCompare(keyB);
      return keyDiff !== 0 ? keyDiff : a.index - b.index;
    })[0]?.device ?? null;
}

function overlayDisplayActiveOf(device) {
  if (device?.displayActive === true || device?.osController?.displayActive === true) return true;
  if (device?.displayActive === false || device?.osController?.displayActive === false) return false;
  return null;
}

/**
 * Order overlay presentation rows without changing device ids or routing.
 * The adapter driving an active desktop output is always the first row; if
 * more than one adapter is active, durable physical identity breaks the tie.
 * Unknown display state is deliberately not guessed from enumeration order.
 */
export function overlayDeviceOrder(devices) {
  return (Array.isArray(devices) ? devices : [])
    .map((device, index) => ({ device, index }))
    .sort((left, right) => {
      const leftActive = overlayDisplayActiveOf(left.device);
      const rightActive = overlayDisplayActiveOf(right.device);
      const activeDiff = Number(rightActive === true) - Number(leftActive === true);
      if (activeDiff !== 0) return activeDiff;
      if (leftActive === true && rightActive === true) {
        const leftKey = typeof left.device?.deviceKey === 'string' && left.device.deviceKey.length > 0
          ? left.device.deviceKey : deviceHardwareKey(left.device);
        const rightKey = typeof right.device?.deviceKey === 'string' && right.device.deviceKey.length > 0
          ? right.device.deviceKey : deviceHardwareKey(right.device);
        const keyDiff = leftKey.localeCompare(rightKey);
        if (keyDiff !== 0) return keyDiff;
      }
      return left.index - right.index;
    })
    .map(({ device }) => device);
}

/** Resolve missing display flags from the adapter's own display route before
 * assigning the user-facing GPU 1/GPU 2 labels. This is read-only and only
 * runs for rows whose inventory did not already carry display proof. */
export async function resolveOverlayDeviceOrder(backend, devices) {
  const rows = Array.isArray(devices) ? devices : [];
  if (typeof backend?.getDisplaySettings !== 'function') return overlayDeviceOrder(rows);
  const enriched = await Promise.all(rows.map(async (device) => {
    if (overlayDisplayActiveOf(device) !== null || !Number.isInteger(device?.id)) return device;
    try {
      const state = await backend.getDisplaySettings(device.id);
      if (!Array.isArray(state?.displays)) return device;
      return {
        ...device,
        displayActive: state.displays.some((display) => display?.flags?.active === true),
      };
    } catch {
      return device;
    }
  }));
  return overlayDeviceOrder(enriched).map((device, index) => ({ ...device, overlayOrdinal: index + 1 }));
}

/** M151: id-only convenience seam for tests and callers that need no key. */
export async function resolvePreferredDeviceId(backend, devices = null) {
  return (await resolvePreferredDevice(backend, devices))?.id ?? null;
}

/**
 * M29: resolve the boot device by durable PCI/BDF identity. A legacy
 * numeric-only setting is deliberately unverified after reorder, so the
 * sorted preferred device is chosen and both identity fields are healed.
 * A persisted durable key that disappeared is refused without rewriting it;
 * boot profile application must never retarget another GPU.
 */
export async function resolveBootDeviceId(backend, store, { getPnpLocationSnapshot = readWindowsPnpLocationSnapshot } = {}) {
  const devices = await backend.listDevices();
  if (devices.length === 0) return null;
  const keyed = devices.map((d) => ({ ...d, deviceKey: d.deviceKey ?? deviceHardwareKey(d) }));
  let settings = null;
  try {
    settings = await store.loadSettings();
  } catch {
    // degraded: never re-persist over an unreadable store
  }
  const persistedKey = typeof settings?.deviceKey === 'string' ? settings.deviceKey : null;
  const exactMatches = persistedKey ? keyed.filter((d) => d.deviceKey === persistedKey) : [];
  if (exactMatches.length > 1) return null;
  let matched = exactMatches[0] ?? null;
  let reconciledPnp = false;
  // Raw startup may see only PCI/BDF rows while settings persist a full PNP
  // instance key. Require the live Windows instance-to-location bridge;
  // shared vendor/device/subsystem IDs cannot identify a physical instance.
  if (!matched && persistedKey) {
    if (pnpParts(persistedKey)) {
      const { device } = resolvePnpDeviceByLiveLocation(persistedKey, keyed, await getPnpLocationSnapshot());
      if (device) {
        matched = device;
        reconciledPnp = true;
      } else return null;
    }
  }
  // A persisted durable identity is an explicit write target. If it has
  // disappeared, refuse boot resolution rather than self-healing to another
  // GPU before apply-on-boot gets its stale-target refusal.
  if (persistedKey && !matched) return null;
  const resolvedDevice = matched ?? keyed[0];
  if (settings && (settings.deviceId !== resolvedDevice.id || (!reconciledPnp && settings.deviceKey !== resolvedDevice.deviceKey))) {
    try {
      const patch = {
        deviceId: resolvedDevice.id,
        // Keep the PNP-first inventory identity durable even though this
        // raw backend selected a PCI/BDF row for this boot.
        deviceKey: reconciledPnp ? settings.deviceKey : resolvedDevice.deviceKey,
      };
      if (typeof store.patchSettings === 'function') await store.patchSettings(patch);
      else await store.saveSettings({ ...settings, ...patch });
    } catch (err) {
      console.log(`[boot] device selection self-heal persist skipped: ${err.message}`);
    }
  }
  return resolvedDevice.id;
}

/**
 * Build the handler map for every whitelisted channel.
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   emit: (channel: string, payload: unknown) => void,
 *   startup?: { get: () => Promise<{ valueExists: boolean, value: string | null, registration?: 'task' | 'run' }>, set: (enabled: boolean) => Promise<unknown>, registrationMode?: 'task' | 'run' },
 *   rtssStartup?: { get: () => Promise<object>, set: (enabled: boolean) => Promise<object>, registrationMode?: 'run' },
 *   driverInfo?: { get: () => Promise<{ driverDate: string | null }> },
 *   intelDriverDownloadService?: {
 *     getStatus: (kind: 'arc'|'pro', version: string) => Promise<object>,
 *     startDownload: (kind: 'arc'|'pro', version: string, onProgress: (progress: object) => void) => Promise<object>,
 *     cancelDownload: (kind: 'arc'|'pro') => Promise<object>,
 *     deleteDownloaded: (kind: 'arc'|'pro', version: string) => Promise<{ deleted: true }>,
 *     installDownloaded: (kind: 'arc'|'pro', version: string) => Promise<object>,
 *   },
 *   sysinfo?: { get: () => Promise<unknown> },  // M4-D: CIM system info (CPU/RAM/video controllers)
 *   windowOps?: {                              // M4-D: injected BrowserWindow ops (title-bar buttons)
 *     minimize: () => Promise<unknown>,
 *     maximizeToggle: () => Promise<unknown>,
 *     close: () => Promise<unknown>,
 *   },
 *   openExternal?: (url: string) => Promise<unknown>,  // M4-H: injected shell.openExternal (the sidebar GitHub link)
 *   registryCatalog?: { get: () => Promise<unknown> },  // M3-A read-side catalog
 *   registryApply?: { apply: (entryId: string, action: string) => Promise<unknown> },  // M3-B elevated apply
 *   fpsAdapter?: { poll: (deviceId: number) => Promise<{ fps: number | null, frameTimeMs: number | null, gpuBusy: number | null, avgFps: number | null, low1Pct: number | null, low01Pct: number | null, p99: number | null } | null>, stop?: () => Promise<void> },
 *   fpsLane?: { poll: (deviceId: number) => Promise<object | null>, stop?: () => Promise<void> } | null,  // Native RTSS foreground-process lane; null in mock/tests - the determinism seam like foregroundApi
 *   rtssOverlay?: { publish: (payload: object) => Promise<unknown>|unknown, updateSettings?: (settings: object) => Promise<unknown>|unknown, setKnownDeviceKeys?: (keys: string[], order?: string[], groups?: string[][]) => unknown, clear?: () => Promise<unknown>|unknown, stop?: () => Promise<void> } | null,  // Native RTSS telemetry OSD publisher
 *   rtssFrameLimiter?: { getFrameLimit?: (options?: object) => Promise<object>, applyFrameLimit?: (options?: object) => Promise<object> } | null,  // Native RTSS profile limiter; IGCL remains the fallback
 *   foregroundApi?: { detect: () => Promise<string | null> },  // M10a: the foreground-window Graphics-API detector (the DEFAULT is the null-returning detector - mock/ui-verify never run the real probe)
 *   memoryUtil?: { detect: () => Promise<number | null> },  // M12/M14: the RAM detector (GlobalMemoryStatusEx -> the USED RAM in BYTES - total - avail; the DEFAULT is the null-returning detector - mock/ui-verify never run the real koffi probe). M17g: the emit-site composition MOVED into the sysStats adapter's FAST lane - this param is kept for call-site compatibility and is no longer consumed by the telemetry push (the fast-lane field replaces it).
 *   sysStats?: { sample: () => Promise<{ cpuUtilPct: number | null, cpuTempC: number | null, cpuFreqMhz: number | null, gpuMemUsedBytes: number | null }>, sampleFast?: () => Promise<object>, sampleSlow?: () => Promise<object>, setTarget?: (target?: object|null) => void, startSlowLane?: (cadenceMs?: number) => void, stopSlowLane?: () => void } | { current: object | null },  // M4-D2: CPU/GPU system stats (OS-formatted counters, single-sample). M17g: the telemetry push samples the FAST lane (sampleFast) per tick - never the slow PowerShell query; the slow lane runs on the adapter's own background timer (startSlowLane/stopSlowLane, tied to the telemetry session lifecycle). M17p: main.js may pass a MUTABLE HOLDER ({ current: null } - the sysStats block lands AFTER registerIpc; the ONE normalize at the top unwraps it per-access; a plain adapter passes through).
 *   lhmTelemetry?: { sampleForTarget: (target?: object|null) => Promise<object|null>, close?: () => Promise<void> },  // LibreHardwareMonitor hardware source; Intel global GPU load is used only with a unique physical-adapter match.
 *   monitorLog?: { append: (sample: object) => Promise<{ ok: boolean, error?: string }> },  // M4-D2: log-to-file writer (monitor-YYYYMMDD.txt)
 *   rebuildTray?: () => Promise<unknown>,
 *   appVersion?: string,
 *   buildCommit?: string,  // About-row build commit (app-version payload); main.js injects it (mock = fixture), default 'unknown'
 *   appLifecycle?: { maintenanceAndRestart?: (action: 'clear-cache'|'reset'|'reset-with-drivers') => Promise<{ ok: boolean, restarting: boolean }>, clearCacheAndRestart: () => Promise<{ ok: boolean, restarting: boolean }> },
 *   buildKind?: 'installed' | 'portable' | 'dev' | 'unknown',  // M4-E: app:build-info
 *   portableWrapperPath?: string | null,  // M98: validated portable wrapper target shared by classification and replacement
 *   startupUpdateCheck?: (options: { buildKind: string, intent: 'startup' | 'manual' }) => Promise<object>,
 *   bootApplyOutcome?: () => ({ ok: boolean, detail: string, at: number } | null),  // M4N: the window-path boot apply's outcome record (main.js injects it; null when no boot apply ran this session)
 *   oldIgcl?: object,            // bundled-2023-runtime adapter (apply-routing)
 *   applyRunner?: object|null,   // elevation-aware apply runner (elevated-apply)
 *   resetVerifyWait?: (ms: number) => Promise<void>, // injectable reset read-back delay for tests
 *   isElevated?: () => boolean,  // elevation probe for the app-elevated channel
 *   mock?: {                     // M2D: mock-only featureset control. When null
 *                                // (real mode) the mock:* channels are NOT
 *                                // registered at all - an honest 404.
 *     listFeaturesets: () => Promise<{ featuresets: Array<{id: string, name: string, tag: string}>, current: string }>,
 *     setFeatureset: (id: string) => Promise<{ featureset: object, devices: object[], caps: object, state: object, health: object, driverDate: string | null }>,
 *     // M4-D2: run the REAL window-path boot-apply code path in mock mode
 *     // (applyRunner-less variant, fallback skipped) + read the mock
 *     // boot-apply log (what the boot apply recorded). ui-verify pins the
 *     // flow through these channels.
 *     runBootApply: () => Promise<{ applied: boolean, reason: string, log: object[] }>,
 *     bootApplyLog: () => Promise<object[]>,
 *   } | null,
 *   overlayOps?: {                 // M5: the injected overlay-window ops (the
 *                                  // windowOps pattern). main.js wires the
 *                                  // real overlay handle; the DEFAULT is the
 *                                  // honest "no overlay window" state (tests
 *                                  // and non-overlay ui-verify variants).
 *     getState: () => Promise<{ exists: boolean, visible: boolean, bounds: object|null, position: string, scale: number, enabled: boolean, hotkeyRegistered: boolean }>,
 *     toggle: () => Promise<unknown>,
 *   },
 *   onOverlaySettings?: (patch: object) => Promise<unknown>,  // M5: the overlay
 *                                  // settings reaction (the rebuildTray
 *                                  // pattern) - called when profiles-settings-
 *                                  // save changed any overlay field; main.js
 *                                  // applies geometry/visibility/hotkey + sends
 *                                  // 'overlay:settings' to the overlay window.
 *   advancedOverlayOps?: {         // M23: the injected ADVANCED-overlay-window
 *                                  // ops (the overlayOps pattern - the M5 HUD
 *                                  // seam, new names). main.js wires the real
 *                                  // panel handle; the DEFAULT is the honest
 *                                  // "no panel" state (tests + non-advanced
 *                                  // variants).
 *     getState: () => Promise<{ exists: boolean, visible: boolean, bounds: object|null, position: 'left'|'right', enabled: boolean, hotkeyRegistered: boolean }>,
 *     toggle: () => Promise<unknown>,
 *   },
 *   advancedOverlayClose?: () => Promise<unknown>,  // M23: the panel's custom
 *                                  // close op (the dedicated
 *                                  // 'advanced-overlay-close' channel - the
 *                                  // main window is never closed by the
 *                                  // panel; the DEFAULT is a no-op).
 *   onAdvancedOverlaySettings?: (patch: object) => Promise<unknown>,  // M23:
 *                                  // the advanced-overlay settings reaction
 *                                  // (the onOverlaySettings pattern) - called
 *                                  // when profiles-settings-save changed any
 *                                  // advancedOverlay* field; main.js applies
 *                                  // geometry/visibility/hotkey + sends
 *                                  // 'advanced-overlay:settings' to the panel.
 * }} ctx
 */
export function createIpcHandlers({
  backend,
  store,
  emit,
  startup = createMockStartup(),
  rtssStartup = createMockRtssStartup(),
  driverInfo = createMockDriverInfo(),
  intelDriverUpdateService = createIntelDriverUpdateService(),
  intelDriverDownloadService = null,
  driverMonitor = null,
  // M4-D: the sysinfo adapter. The DEFAULT is the MOCK fixture (never
  // spawns PowerShell); main.js injects the cached CIM result in the
  // product path.
  sysinfo = createMockSysinfo(),
  // M4-D: the injected BrowserWindow ops for the integrated title bar. The
  // DEFAULT is no-ops (tests + mock mode never touch a real window);
  // main.js wires the real BrowserWindow in the product path (and counting
  // probes in --ui-verify mode).
  windowOps = {
    minimize: async () => {},
    maximizeToggle: async () => {},
    close: async () => {},
  },
  // M4-H (D1): the injected shell.openExternal op (the sidebar GitHub
  // link). The DEFAULT is a no-op (tests + mock mode never open a browser);
  // main.js wires shell.openExternal in the product path (and a counting
  // probe in --ui-verify mode).
  openExternal = async () => {},
  // M3-A: the registry-catalog adapter. The DEFAULT is the MOCK (never runs
  // reg.exe); ipc.js injects the real adapter in the product path. The
  // catalog is read-side only - the M3-B apply channel is 'registry-apply'.
  registryCatalog,
  // M3-B: the registry-apply adapter. The DEFAULT is the MOCK (never spawns
  // PowerShell, never elevates); ipc.js injects the Electron compatibility
  // adapter for standalone runs and unelevated Tauri fallback. Already-
  // elevated non-mock Tauri applies are intercepted by the native host.
  // The mock catalog + mock apply SHARE one registry state so the next read
  // reflects the simulated action.
  registryApply,
  // M4-D2: the system-stats adapter (CPU util/freq/temp + GPU memory).
  // The DEFAULT is the MOCK (fixed deterministic values, never spawns
  // PowerShell - ui-verify pins are deterministic); ipc.js injects the
  // real rolling-delta adapter in the product path. sample() is called on
  // every telemetry tick; its values ride the pushed telemetry sample.
  sysStats = createMockSysStats(),
  onSysStatsReady = () => {},
  // Production injects one shared LibreHardwareMonitor bridge. Tests and
  // mock mode leave it absent so deterministic fixtures never touch
  // privileged hardware access.
  lhmTelemetry = null,
  // M4-D2: the log-to-file writer (monitor-YYYYMMDD.txt). The DEFAULT is a no-op (tests never
  // write to Documents); ipc.js injects the real writer in the product
  // path (dir: RID_MOCK_LOG_DIR ?? app.getPath('documents')).
  monitorLog = { append: async () => ({ ok: true }) },
  // M2b-B: the FPS adapter. The DEFAULT is the mock (always unavailable -
  // never loads koffi/dxgi); ipc.js injects the real DXGI adapter in the
  // product path. On this machine the real adapter may also degrade to
  // null (DXGI unavailable), so mock and product agree on 'unavailable'.
  fpsAdapter = { poll: async () => null },
  // Native RTSS is the preferred FPS/frametime source when it has a fresh
  // target-process sample. The handler consults it first and falls back to
  // the DXGI desktop-presentation tier when RTSS is absent or idle.
  // Mock/ui-verify keeps this null as the deterministic seam.
  fpsLane = null,
  // Product mode may inject the native RTSS telemetry OSD publisher. It is
  // deliberately separate from the read-only FPS lane above: telemetry
  // publishing must remain a best-effort consumer and never delay or fail a
  // normal renderer sample.
  rtssOverlay = null,
  // Native Tauri telemetry owns the renderer sample stream. Electron still
  // publishes relayed samples to RTSS, but must not start a second set of
  // telemetry lanes or emit duplicate renderer samples.
  nativeTelemetry = false,
  // RTSS's profile-backed frame limiter. This is independent of the OSD
  // publisher and is deliberately optional: every failed RTSS read/write
  // falls through to the existing IGCL limiter path.
  rtssFrameLimiter = null,
  // Main-process arbiter for the Graphics base FPS limit and Arc Sleep's
  // temporary global RTSS cap.
  arcSleepController = null,
  // M10a: the foreground-window Graphics-API detector (the overlay's FPS-row
  // badge). The DEFAULT is the null-returning detector (tests + mock/
  // ui-verify NEVER run the real koffi probe - the determinism seam:
  // main.js wires the real detector ONLY in the non-mock path); the
  // ipc-core fps-poll handler composes its result into the sample.
  foregroundApi = { detect: async () => null },
  // M12: the RAM-utilization detector (GlobalMemoryStatusEx -> the USED
  // RAM in BYTES - total - avail - the Memory row's source). The DEFAULT
  // is the null-returning detector (the same determinism seam: main.js
  // wires the real detector ONLY in the non-mock path; the mock fixture's
  // memoryUsedBytes 12400000000 wins over it - the fixture-wins
  // composition); the ipc-core telemetry emit sites compose its result
  // into the pushed sample.
  memoryUtil = { detect: async () => null },
  rebuildTray = async () => {},
  appVersion = PKG_VERSION,
  buildCommit = 'unknown',
  // M52: injected app lifecycle seam; default/test action does not exit.
  appLifecycle = { maintenanceAndRestart: async () => ({ ok: false, restarting: false }), clearCacheAndRestart: async () => ({ ok: false, restarting: false }) },
  // M4-E: the distribution kind for the app:build-info channel ('dev' in
  // tests; main.js injects 'installed' | 'portable' | 'dev').
  buildKind = 'dev',
  portableWrapperPath = null,
  startupUpdateCheck = null,
  updateDownloadOperation = null,
  // M4N (A.1): the window-path boot apply's outcome record (main.js
  // injects the session record; null when no boot apply ran this session -
  // the DEFAULT is null, tests never have a boot apply).
  bootApplyOutcome = () => null,
  // M2C-C: the 2023-runtime adapter + the elevation-aware apply runner.
  // Defaults: a no-op old runtime (never loads the DLL) and no runner
  // (applies run in-process) - safe for tests and mock mode.
  oldIgcl = createNullOldIgcl(),
  applyRunner = null,
  resetVerifyWait = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  isElevated = detectElevated,
  mock = null,
  // M5: the injected overlay-window ops. The DEFAULT is the honest
  // "no overlay window" state (tests + non-overlay variants never have one);
  // main.js wires the real overlay handle in the product path + the
  // RID_MOCK_OVERLAY=1 ui-verify variant.
  overlayOps = {
    getState: async () => ({ exists: false, visible: false, bounds: null, position: 'top-left', scale: 1, enabled: false, hotkeyRegistered: false }),
    toggle: async () => {},
    resize: async () => {},
  },
  // M5: the overlay settings reaction (the rebuildTray pattern) - called
  // when profiles-settings-save changed any overlay field. The DEFAULT is
  // a no-op; main.js applies the geometry/visibility/hotkey + sends
  // 'overlay:settings' DIRECTLY to the overlay window.
  onOverlaySettings = async () => {},
  // M23: the injected ADVANCED-overlay-window ops (the M5 overlayOps seam,
  // new names - the AMD-Adrenaline-style interactive side panel). The
  // DEFAULT is the honest "no panel" state (tests + non-advanced variants
  // never have one); main.js wires the real panel handle in the product
  // path + the RID_MOCK_ADV_OVERLAY=1 ui-verify variant.
  advancedOverlayOps = {
    getState: async () => ({ exists: false, visible: false, bounds: null, position: 'right', enabled: false, hotkeyRegistered: false }),
    toggle: async () => {},
  },
  // M23: the advanced-overlay settings reaction (the onOverlaySettings
  // pattern) - called when profiles-settings-save changed any
  // advancedOverlay* field. The DEFAULT is a no-op; main.js applies the
  // geometry/visibility/hotkey + sends 'advanced-overlay:settings'
  // DIRECTLY to the panel window.
  onAdvancedOverlaySettings = async () => {},
  onPostprocessScaleHotkeySettings = async () => ({ registered: false }),
  getPostprocessScaleHotkeyState = async () => ({ registered: false }),
  // M23: the panel's custom close op - the dedicated 'advanced-overlay:close'
  // channel's handler (the DEFAULT is a no-op; main.js wires it to the panel
  // handle's session hide - the main window is never closed by the panel).
  advancedOverlayClose = async () => {},
  // M17f: the sysman power-limits consumer (src/main/sysman/power-limits.js)
  // - the PL2 companion + the 'power-limits:read' channel source. The
  // DEFAULT is null (tests/mock degrade to the honest '-' read-out + no
  // companion); main.js wires the REAL adapter in the product path and the
  // MOCK seam in mock/ui-verify mode.
  sysmanPowerLimits = null,
  applyLock = withGpuApplyLock,
  // M17c: the vendor-telemetry lane (non-Intel GPU readouts - the
  // no-device telemetry path's hook). The DEFAULT resolves the NVML/ADL
  // adapter from the sysinfo controller vendor (RID_MOCK_VENDOR=nvml|adl
  // substitutes the fixture adapter for tests/ui-verify); an absent DLL
  // degrades to the null adapter - honest no vendor readouts, never a
  // crash.
  vendorTelemetry = createVendorTelemetry({ sysinfo }),
  vendorTelemetryFactory = null,
  gameProfiles = null,
  postprocessSharpening = null,
  gameScan = createGameScanAdapter(),
  chooseGameExecutable = async () => null,
  gameArtwork = async () => null,
  recordingStore = null,
  recordingCopyFile = async () => false,
  recordingEngine = null,
  recordingRuntimeAcquire = async () => recordingEngine?.getState?.() ?? null,
  recordingRuntimeRelease = async () => recordingEngine?.getState?.() ?? null,
  recordingRuntimeShutdownIfIdle = async () => recordingEngine?.shutdownIfIdle?.() ?? null,
  recordingLifecycle = null,
  recordingEditor = null,
  chooseRecordingDirectory = async () => null,
  chooseMonitorLogDirectory = async () => null,
  openRecordingFolder = async () => {},
  refreshRecordingHotkeys = async () => null,
  getRecordingHotkeyState = () => ({ registered: {}, conflicts: {}, error: null }),
  recordingProcessList = null,
  recordingCaptureTargets = null,
  stabilityLab = null,
  stabilityStore = null,
  stabilityWorkload = null,
  wheaMonitor = null,
  overlayLayoutStore = null,
  obsStream = null,
  applyOverlayLayout = async () => {},
}) {
  // D2: the real app injects its sidecar store, while tests can provide an
  // in-memory adapter. The fallback is isolated to the ProfileStore data
  // directory and is never consulted unless a game-profile channel is used.
  if (!gameProfiles) {
    gameProfiles = store?.dir ? new GameProfileStore({ dir: store.dir }) : {
      _items: [],
      _catalog: [],
      _settings: [],
      async load(validIds) { return this._items.filter((item) => !validIds || validIds.has(item.profileId)); },
      async upsert(item) { this._items = [...this._items.filter((x) => !(x.profileId === item.profileId && x.exePath === item.exePath)), item]; return this._items; },
      async delete(profileId, exePath) { this._items = this._items.filter((x) => !(x.profileId === profileId && x.exePath === exePath)); return this._items; },
      async cleanupProfile(profileId) {
        this._items = this._items.filter((x) => x.profileId !== profileId);
        this._settings = this._settings.map((item) => ({
          ...item,
          tuningProfileId: item.tuningProfileId === profileId ? null : item.tuningProfileId,
          gpuProfiles: Array.isArray(item.gpuProfiles) ? item.gpuProfiles.map((assignment) => assignment.tuningProfileId === profileId
            ? { ...assignment, tuningProfileId: null }
            : assignment) : item.gpuProfiles,
        }));
        return this._items;
      },
      async loadCatalog() { return { catalog: this._catalog, settings: this._settings }; },
      async syncCatalog(entries) { this._catalog = [...this._catalog, ...entries.filter((entry) => !this._catalog.some((x) => x.exePath === entry.exePath))]; return this._catalog; },
      async addCatalogEntry(entry) { this._catalog = [...this._catalog.filter((x) => x.exePath !== entry.exePath), entry]; return { catalog: this._catalog, settings: this._settings }; },
      async saveSettings(item) { this._settings = [...this._settings.filter((x) => x.exePath !== item.exePath), item]; return item; },
      async deleteSettings(exePath) { this._settings = this._settings.filter((x) => x.exePath !== exePath); return { catalog: this._catalog, settings: this._settings }; },
    };
  }
  // D2: legacy profile deletion and sidecar association mutations share one
  // main-process gate.  The two stores remain separate files, but no queued
  // association save can validate a profile and then land after that profile
  // has been deleted.
  let gameProfileMutation = Promise.resolve();
  const serializeGameProfileMutation = (work) => {
    const next = gameProfileMutation.then(work, work);
    gameProfileMutation = next.catch(() => {});
    return next;
  };
  // M17p: the sysStats by-value capture fix (S4/N1-r2) - THE ONE NORMALIZE
  // at the top (the plan's unwrap expression): main.js passes a MUTABLE
  // HOLDER ({ current: null } - the sysStats block lands AFTER registerIpc,
  // so the adapter is assigned into the holder after this call; a by-value
  // capture here would freeze null forever). A holder-shaped sysStats is
  // rebound to a per-access forwarding shim - the telemetry and target
  // selection consumption sites
  // (the no-device + device telemetry pushes + the slow-lane lifecycle)
  // and the defaults + the plain-adapter tests stay untouched; a plain
  // adapter passes through unchanged. The shim is null-safe: before the
  // holder lands (never in practice - telemetry starts after the block),
  // a call degrades to undefined, which the sites' try/catch swallow.
  let reconcileSysStatsReady = async () => {};
  let initialTelemetrySelectionReady = false;
  let resolveInitialTelemetrySelection;
  const initialTelemetrySelection = new Promise((resolve) => { resolveInitialTelemetrySelection = resolve; });
  const markInitialTelemetrySelectionReady = () => {
    if (initialTelemetrySelectionReady) return;
    initialTelemetrySelectionReady = true;
    resolveInitialTelemetrySelection();
  };
  if (sysStats && typeof sysStats === 'object' && 'current' in sysStats) {
    const holder = sysStats;
    let pendingTargetArgs = null;
    let hasPendingTarget = false;
    const previousReady = typeof holder.onReady === 'function' ? holder.onReady : null;
    holder.onReady = () => {
      const finishReady = () => {
        // Reapply the latest selected GPU before Arc Sleep can sample the
        // adapter. A lane may have resolved its target while readiness waited.
        if (hasPendingTarget) {
          try { holder.current?.setTarget?.(...pendingTargetArgs); } catch { /* target reconciliation is best effort */ }
        }
        try { previousReady?.(); } catch { /* readiness hooks are best effort */ }
        try { onSysStatsReady(); } catch { /* Arc Sleep sampler readiness is best effort */ }
        void reconcileSysStatsReady().catch(() => {});
      };
      const waitForStableTargetStarts = async () => {
        // The adapter often lands before renderer boot has resolved the
        // persisted selection. Wait for a selected target or the explicit
        // null-device startup signal before exposing it to Arc Sleep.
        if (!initialTelemetrySelectionReady) await initialTelemetrySelection;
        while (true) {
          const targetStarts = [...telemetryTargetStarting.values()].map((entry) => entry.promise);
          if (targetStarts.length === 0) {
            // Yield once so starts queued by the preceding resolution can
            // publish their barriers before readiness declares the set stable.
            await Promise.resolve();
            if (telemetryTargetStarting.size === 0) break;
            continue;
          }
          await Promise.allSettled(targetStarts);
        }
        finishReady();
      };
      if (initialTelemetrySelectionReady && telemetryTargetStarting.size === 0) finishReady();
      else void waitForStableTargetStarts();
    };
    sysStats = {
      sample: (...args) => holder.current?.sample?.(...args),
      sampleFast: (...args) => holder.current?.sampleFast?.(...args),
      sampleForTarget: (...args) => holder.current?.sampleForTarget?.(...args),
      sampleGpuUtilForTarget: (...args) => holder.current?.sampleGpuUtilForTarget?.(...args),
      registerTarget: (...args) => holder.current?.registerTarget?.(...args),
      sampleSlow: (...args) => holder.current?.sampleSlow?.(...args),
      setTarget: (...args) => {
        pendingTargetArgs = args;
        hasPendingTarget = true;
        return holder.current?.setTarget?.(...args);
      },
      startSlowLane: (...args) => holder.current?.startSlowLane?.(...args),
      stopSlowLane: (...args) => holder.current?.stopSlowLane?.(...args),
      // Slice B (F2): effective-cadence seam for the dedicated GPU-util
      // lane (forwarded like the slow-lane lifecycle pair above).
      setGpuUtilLaneCadenceMs: (...args) => holder.current?.setGpuUtilLaneCadenceMs?.(...args),
      getGpuUtilLaneCadenceMs: (...args) => holder.current?.getGpuUtilLaneCadenceMs?.(...args),
    };
  }
  // M3-A/M3-B mock defaults: the read + apply mock adapters share ONE mock
  // registry state (in-memory; never touches the real registry), so a mock
  // apply flips the very next mock read. When either adapter is injected,
  // both are product/real or test-injected - a shared state is only built
  // for the default pair.
  const mockRegistryState = registryCatalog && registryApply ? null : createMockRegistryState();
  const catalogAdapter = registryCatalog ?? createMockRegistryCatalog(REGISTRY_CATALOG, { state: mockRegistryState });
  const registryApplyAdapter = registryApply ?? createMockRegistryApply(REGISTRY_CATALOG, { state: mockRegistryState });
  /**
   * 1.0.1 no-Intel round (m3): the SENTINEL key for the no-device telemetry
   * mode (telemetry-start(null)) in the shared telemetry Map. A real device
   * id is always a non-negative integer, so -1 can never collide.
   */
  const NULL_DEVICE_KEY = -1;
  // Main-renderer selection pushes carry a monotonic session generation. This
  // remains in memory even when deviceSet could not persist the new choice.
  let latestMainSelectionGeneration = -1;
  // The elevated apply worker has its own OldIgcl instance. Keep the accepted
  // temperature setpoint in the main process as well so a later settings read
  // remains identity-scoped after a worker-backed apply.
  const acceptedTemperatureLimits = new Map();
  const acceptedTemperatureKey = (deviceId, deviceKey, physicalTarget) => {
    const stable = deviceKey
      ?? physicalTarget?.legacyDeviceKey
      ?? physicalTarget?.deviceKey
      ?? (physicalTarget?.pciVendorId !== undefined && physicalTarget?.pciDeviceId !== undefined
        ? `${physicalTarget.pciVendorId}:${physicalTarget.pciDeviceId}:${JSON.stringify(physicalTarget.bdf ?? null)}`
        : null);
    return stable ? `key:${String(stable)}` : `id:${Number.isInteger(deviceId) ? deviceId : 0}`;
  };
  /** @type {Map<number, TelemetryService | { stop: () => Promise<void> }>} */
  const telemetry = new Map();
  const telemetrySelectedTargets = new Map();
  /** The most recent fully composed sample for each active telemetry lane.
   * The advanced overlay can open between timer ticks, so it needs a
   * read-on-demand snapshot in addition to the push stream. */
  const latestTelemetry = new Map();
  const labStore = stabilityStore ?? new StabilityStore({ dir: store?.dir });
  let stabilityService = stabilityLab;
  // Settings patches are read-modify-write operations. Serialize them so a
  // Monitoring log toggle cannot be overwritten by an unrelated Settings,
  // Profiles, or Overlay save that started from the previous snapshot.
  let settingsSaveQueue = Promise.resolve();
  const queueSettingsSave = (operation) => {
    const queued = settingsSaveQueue.then(operation, operation);
    settingsSaveQueue = queued.then(() => undefined, () => undefined);
    return queued;
  };
  const emitTelemetry = (payload) => {
    const key = Number.isInteger(payload?.deviceId) ? payload.deviceId : NULL_DEVICE_KEY;
    latestTelemetry.set(key, payload);
    emit('telemetry:sample', payload);
    try {
      void rtssOverlay?.publish?.({ telemetry: payload });
    } catch {
      // The RTSS OSD is an optional native consumer. A missing mapping or a
      // transient renderer lock must never break Arc Power telemetry delivery.
    }
  };

  // The production telemetry contract is intentionally source-specific:
  // LibreHardwareMonitor owns CPU/RAM/GPU hardware readouts. Windows GPU
  // Engine owns the single adapter-utilization value because it follows the
  // Task Manager busiest-engine policy; LHM's Intel GCL load remains the
  // fallback when the fresh per-adapter Windows value is unavailable.
  // RTSS owns FPS/frametime.
  // Removing the old IGCL/sys-stats readout fields here prevents stale native
  // values from silently winning when the preferred provider is unavailable.
  const LHM_GPU_INVENTORY_TTL_MS = 1500;
  let lhmGpuInventory = [];
  let lhmGpuInventoryAt = 0;
  let lhmGpuInventoryPromise = null;
  const currentLhmGpuInventory = async () => {
    const now = Date.now();
    if (lhmGpuInventoryAt > 0 && now - lhmGpuInventoryAt < LHM_GPU_INVENTORY_TTL_MS) {
      return lhmGpuInventory;
    }
    if (lhmGpuInventoryPromise) return lhmGpuInventoryPromise;
    const pending = (async () => {
      try {
        const rows = await backend.listDevices?.();
        lhmGpuInventory = Array.isArray(rows) ? rows : [];
      } catch {
        // No complete inventory means LHM's PCI-only utilization cannot be
        // safely routed; the caller will use the Windows per-adapter source.
        lhmGpuInventory = [];
      }
      lhmGpuInventoryAt = Date.now();
      return lhmGpuInventory;
    })().finally(() => {
      if (lhmGpuInventoryPromise === pending) lhmGpuInventoryPromise = null;
    });
    lhmGpuInventoryPromise = pending;
    return pending;
  };
  const composeHybridTelemetry = async (target, deviceSample = null) => {
    if (!lhmTelemetry || typeof lhmTelemetry.sampleForTarget !== 'function') return null;
    let hardware = null;
    try { hardware = await lhmTelemetry.sampleForTarget(target); } catch { hardware = null; }
    let systemSample = {};
    try { systemSample = await sysStats.sampleForTarget?.(target) ?? {}; } catch { systemSample = {}; }
    let engineGpuUtilPct = null;
    let engineGpuUtilSource = null;
    let engineGpuUtilAuthoritative = false;
    // The explicit reader applies the per-adapter freshness window. Only use
    // sampleForTarget's cached field in minimal test doubles that do not
    // expose that freshness-aware seam; never let a stale real cache win.
    if (typeof sysStats.sampleGpuUtilForTarget === 'function') {
      let engine = { gpuUtilPct: null };
      try {
        engine = await sysStats.sampleGpuUtilForTarget(target) ?? engine;
      } catch { /* honest null utilization */ }
      engineGpuUtilAuthoritative = engine?.gpuUtilAuthoritative === true;
      engineGpuUtilSource = typeof engine?.gpuUtilSource === 'string'
        ? engine.gpuUtilSource
        : null;
      engineGpuUtilPct = Number.isFinite(engine?.gpuUtilPct)
        && engine.gpuUtilPct >= 0
        && engine.gpuUtilPct <= 100
        ? engine.gpuUtilPct
        : null;
    } else {
      engineGpuUtilPct = Number.isFinite(systemSample?.gpuUtilPct)
        && systemSample.gpuUtilPct >= 0
        && systemSample.gpuUtilPct <= 100
        ? systemSample.gpuUtilPct
        : null;
    }
    let lhmGpuUtilPct = Number.isFinite(hardware?.gpuUtilPct)
      && hardware.gpuUtilPct >= 0
      && hardware.gpuUtilPct <= 100
      ? hardware.gpuUtilPct
      : null;
    if (engineGpuUtilPct === null && lhmGpuUtilPct !== null && !engineGpuUtilAuthoritative) {
      const inventory = await currentLhmGpuInventory();
      if (!lhmGpuUtilizationTargetIsUnique(target, inventory)) lhmGpuUtilPct = null;
    } else if (engineGpuUtilPct === null && engineGpuUtilAuthoritative) {
      // The native/PDH Windows GPU lane is the requested Task Manager-aligned
      // source. While it is warming or stale, do not replace it with an
      // unrelated device-wide LHM percentage that can under-report 3D work.
      lhmGpuUtilPct = null;
    }
    const gpuUtilPct = engineGpuUtilPct ?? lhmGpuUtilPct;
    const gpuUtilSource = engineGpuUtilPct !== null
      ? engineGpuUtilSource ?? 'windows-gpu-engine'
      : lhmGpuUtilPct !== null
        ? 'libre-hardware-monitor'
        : null;
    const base = { ...systemSample, ...(deviceSample ?? {}) };
    for (const key of [
      'utilPct', 'gpuUtilPct', 'gpuClockMhz', 'memClockMhz', 'tempC',
      'vramTempC', 'gpuVoltageV', 'powerW', 'fanRpm', 'gpuMemUsedBytes',
      'gpuMemorySource',
    ]) delete base[key];
    // LHM returns a complete object shape with null values for unsupported
    // sensors. Do not let those placeholders erase a valid native CPU/RAM
    // sample; only a real LHM value should replace the system lane.
    const merged = { ...base };
    for (const [key, value] of Object.entries(hardware ?? {})) {
      if (value !== null && value !== undefined) merged[key] = value;
    }
    return {
      ...merged,
      gpuUtilPct,
      // Keep the legacy renderer contract working while making the selected
      // source explicit; no IGCL utilization value reaches any consumer.
      utilPct: gpuUtilPct,
      gpuUtilSource,
    };
  };
  const sampleAuthoritativeGpuUtil = async (target) => {
    if (typeof sysStats.sampleGpuUtilForTarget !== 'function') return null;
    try {
      return await sysStats.sampleGpuUtilForTarget(target);
    } catch {
      return null;
    }
  };
  // M151: device-preferred-get may be called concurrently by the main window
  // and either overlay. Deduplicate only the currently running probe. Do not
  // retain a completed result: active display topology can change without an
  // inventory id/name change, so every later request must re-read it.
  let preferredSelectionPromise = null;
  const preferredSelection = async () => {
    if (preferredSelectionPromise) return preferredSelectionPromise;
    const promise = (async () => {
      const devices = await backend.listDevices();
      const device = await resolvePreferredDevice(backend, devices);
      return {
        deviceId: device?.id ?? null,
        deviceKey: typeof device?.deviceKey === 'string' && device.deviceKey.length > 0
          ? device.deviceKey : device ? deviceHardwareKey(device) : null,
      };
    })();
    preferredSelectionPromise = promise;
    try {
      return await promise;
    } finally {
      if (preferredSelectionPromise === promise) preferredSelectionPromise = null;
    }
  };
  /** Overlay-only secondary GPU services. The main renderer keeps one
   * selected-device service; the HUD may additionally subscribe to every
   * other inventory row without changing the selected-device state flow. */
  const overlayTelemetry = new Map();
  // Dashboard and Basic Overlay are separate consumers. Keep their desired
  // identity sets independently and reconcile the union, so a late settings
  // refresh from one renderer cannot stop the other renderer's lanes.
  const overlayTelemetryOwners = new Map();
  let overlayTelemetryRequestQueue = Promise.resolve();
  // Vendor telemetry factories own their adapter instance. Overlay OS-only
  // rows therefore use independent lanes instead of rebinding the main
  // renderer's singleton adapter.
  const stopOverlayTelemetry = async () => {
    // Snapshot + clear before awaiting: a newer start may install lanes while
    // an older teardown is still closing its services; it must not close the
    // newer map entries.
    const services = [...overlayTelemetry.values()];
    overlayTelemetry.clear();
    for (const svc of services) {
      try { await svc.stop?.(); } catch { /* best effort */ }
    }
  };
  let telemetryGeneration = 0;
  let overlayTelemetryGeneration = 0;
  // Invalidates an asynchronous RTSS inventory/settings reconciliation when
  // the telemetry session is torn down. A boot-time settings read can finish
  // after stopAllTelemetry(), but it must never resurrect a secondary lane.
  let rtssOverlayLifecycle = 0;
  // A newer settings or device-selection request supersedes an older RTSS
  // inventory read, even while the same telemetry session remains alive.
  let rtssOverlaySyncGeneration = 0;
  const cleanupStaleTelemetryStartup = async ({ generation, timer = null, vendor = null, service = null }) => {
    if (generation === telemetryGeneration) return false;
    clearInterval(timer);
    try { await service?.stop?.(); } catch { /* stale startup */ }
    try { await vendor?.close?.(); } catch { /* stale startup */ }
    // A deferred slow-lane start can arm its timer after telemetry-stop has
    // already returned. Pass the startup generation so an adapter that tracks
    // ownership cannot tear down a newer session's lane.
    try { await sysStats.stopSlowLane?.(generation); } catch { /* stale startup */ }
    return true;
  };


  /**
   * 1.0.1 no-Intel round: the no-device telemetry mode - a sentinel-keyed
   * timer pushing sys-stats-ONLY samples (t: Date.now() + the 4 sys-stats
   * fields, all OS-level counters that work on ANY GPU). The device
   * telemetry fields are absent, so the GPU tiles/readouts honestly stay
   * '-' while the CPU util/temp + GPU-memory tiles go live. Same cadence
   * as the device TelemetryService (the overlay polling-rate - the
   * store's overlayPollMs, default 600 ms - M17g: the stock polling rate
   * is 600 ms; M17e round-2 N3); the
   * boot-level log-to-file subscription consumes the same telemetry:sample
   * push, so log-file logging works for free.
   * M14: the sample CARRIES the used-RAM-bytes field from the sysStats
   * adapter's FAST lane (the M17g move - the emit-site composition is
   * replaced by the fast-lane field; the fixture's memoryUsedBytes
   * 12400000000 rides the push while the null-returning mock detector
   * stays unrun). The M17c vendor used-VRAM still wins over it (the
   * device-wins precedence - the NVML used-VRAM is the better source on
   * NVIDIA).
   * M17g: the push samples the FAST lane per tick (ms-fast native reads,
   * never PowerShell) and emits IMMEDIATELY with the merged cache
   * (fast ?? slow); the slow PowerShell query is NEVER awaited inline -
   * the slow lane runs on the adapter's own background timer
   * (startSlowLane/stopSlowLane, tied to the telemetry session
   * lifecycle - stopped with stopAllTelemetry).
   */
  const startNullTelemetry = async () => {
    const active = telemetry.get(NULL_DEVICE_KEY);
    if (active) {
      // A renderer may attach after another window started null/focus-
      // unavailable mode. Refresh the shared lane so its first snapshot is
      // available immediately instead of waiting for the next interval.
      try { await active.sampleNow?.(); } catch { /* retain the live lane */ }
      return;
    }
    const generation = ++telemetryGeneration;
    // M17e (round-2 N3): the no-Intel lane honors the overlay polling-rate
    // slider too - the SAME store read as startTelemetry (the pollMs is
    // read ONCE at start; a change RESTARTS the null push with the new
    // interval via the live-restart reaction below).
    let pollMs = OVERLAY_POLL_MS_DEFAULT;
    try {
      const s = await store.loadSettings();
      pollMs = clampOverlayPollMs(s.overlayPollMs);
    } catch {
      // a store read failure keeps the default cadence
    }
    if (generation !== telemetryGeneration) return;
    // Slice B (F2): the dedicated GPU-util lane follows the same effective
    // cadence as this push (stored in sys-stats; applied at timer
    // creation/recreation - a running timer is re-created cleanly there).
    try { sysStats.setGpuUtilLaneCadenceMs?.(pollMs); } catch { /* best effort */ }
    if (lhmTelemetry) {
      const sampleNow = async () => {
        const hybrid = await composeHybridTelemetry(null);
        if (generation !== telemetryGeneration) return false;
        emitTelemetry({
          t: Date.now(),
          deviceId: null,
          sessionGeneration: generation,
          ...(hybrid ?? {}),
        });
        return true;
      };
      const timer = setInterval(() => { void sampleNow(); }, pollMs);
      telemetry.set(NULL_DEVICE_KEY, {
        stop: async () => clearInterval(timer),
        sampleNow,
      });
      await sampleNow();
      return;
    }
    // M17c: the vendor-telemetry lane - the no-device path hook. When the
    // ACTIVE device is non-Intel, the sysinfo controller vendor selects
    // the first available of [NVML, ADL] matching it; the adapter's
    // readouts (gpuClockMhz/tempC/utilPct/powerW/gpuMemUsedBytes/fanRpm -
    // the TelemetrySample shape) compose into the pushed sample, so the
    // overlay/monitoring render stays unchanged. Absent DLL / no vendor ->
    // null adapter (the honest '-' per field - never a crash).
    let vendor = null;
    try {
      vendor = await vendorTelemetry.start();
    } catch {
      vendor = null; // a lane failure must never break the no-device timer
    }
    if (await cleanupStaleTelemetryStartup({ generation, vendor })) return;
    const sampleNow = async () => {
      // M17g: sample the FAST lane per tick (ms-fast:
      // GetSystemTimes/MSR/GlobalMemoryStatusEx - never PowerShell) and merge
      // the slow-lane cache. Each source degrades independently so one
      // unavailable probe does not suppress an otherwise useful first sample.
      let extra = {};
      try { extra = await sysStats.sampleFast(); } catch { /* honest empty OS fields */ }
      let vendorSample = null;
      try { vendorSample = vendor ? await vendor.sample() : null; } catch { vendorSample = null; }
      if (generation !== telemetryGeneration) return false;
      emitTelemetry({
        t: Date.now(),
        deviceId: null,
        sessionGeneration: generation,
        // Precedence identical to the other vendor lanes: OS utilization
        // wins; a present vendor used-VRAM wins with the OS fallback for
        // gpuMemUsedBytes; the vendor fills temp/clock/power. System RAM
        // (memoryUsedBytes) stays OS-only - the merge result is spread first,
        // then pinned to the OS value so GPU bytes can never contaminate it.
        ...composeNullLaneSample(extra, vendorSample),
      });
      return true;
    };
    const timer = setInterval(() => { void sampleNow(); }, pollMs);
    // M17g: the slow lane starts WITH the no-device session (the
    // background PowerShell cadence refreshing the remaining OS-counter
    // fields; stopped with stopAllTelemetry - the idempotent start in the
    // adapter keeps one timer across the telemetry sessions).
    try { await sysStats.startSlowLane?.(undefined, generation); } catch { /* best effort */ }
    if (await cleanupStaleTelemetryStartup({ generation, timer, vendor })) return;
    telemetry.set(NULL_DEVICE_KEY, {
      stop: async () => {
        clearInterval(timer);
        try { await vendor?.close?.(); } catch { /* best effort */ }
      },
      sampleNow,
    });
    // Null/focus-unavailable mode has the same immediate-first-sample
    // contract as a device lane. This keeps CPU/OS telemetry populated on
    // startup even when no safe GPU target can be focused.
    await sampleNow();
  };

  const startTelemetryLane = async (deviceId, onTargetSelected = () => {}) => {
    if (telemetry.has(deviceId)) return;
    const generation = ++telemetryGeneration;
    // M17e (round-2 N4, the overlay polling-rate slider): the telemetry
    // DEFAULT is 600 ms (M17g: the stock polling rate is 600 ms;
    // telemetry-service.js) - the overlay's tick reads
    // pollMs ONCE at svc.start() (a change RESTARTS the push with the new
    // interval - the live-restart reaction in profiles-settings-save).
    let pollMs = OVERLAY_POLL_MS_DEFAULT;
    try {
      const s = await store.loadSettings();
      pollMs = clampOverlayPollMs(s.overlayPollMs);
    } catch {
      // a store read failure keeps the default cadence
    }
    if (generation !== telemetryGeneration) return;
    // Slice B (F2): the dedicated GPU-util lane follows this lane's
    // effective cadence (see startNullTelemetry).
    try { sysStats.setGpuUtilLaneCadenceMs?.(pollMs); } catch { /* best effort */ }
    // M30: an OS-only inventory row keeps the same selected-device telemetry
    // contract, but its measurements come from the matching vendor adapter
    // (or the selected OS stats only).  It must never enter the IGCL service
    // with another adapter's numeric id.
    const target = await backend.getDeviceTarget?.(deviceId);
    if (generation !== telemetryGeneration) return;
    telemetrySelectedTargets.set(deviceId, target ?? null);
    const telemetryAliases = Array.isArray(target?.deviceKeys) ? [...target.deviceKeys] : null;
    // Keep a numeric id as an internal lane key only. A synthetic `id:N`
    // deviceKey in the shared payload looks like a durable identity and makes
    // the Advanced Overlay reject otherwise valid identity-less samples.
    const stableDeviceKey = target?.deviceKey
      ?? (Array.isArray(telemetryAliases) ? telemetryAliases[0] : null)
      ?? null;
    try { await sysStats.setTarget?.(target); } catch { /* stale OS target degrades to null fields */ }
    markInitialTelemetrySelectionReady();
    onTargetSelected();
    if (generation !== telemetryGeneration) return;
    if (lhmTelemetry) {
      const sampleNow = async () => {
        const hybrid = await composeHybridTelemetry(target);
        if (generation !== telemetryGeneration) return false;
        emitTelemetry({
          t: Date.now(),
          deviceId,
          deviceKey: stableDeviceKey,
          deviceKeys: telemetryAliases ? [...new Set([stableDeviceKey, ...telemetryAliases].filter(Boolean))] : null,
          deviceName: target?.name ?? null,
          sessionGeneration: generation,
          ...(hybrid ?? {}),
        });
        return true;
      };
      const timer = setInterval(() => { void sampleNow(); }, pollMs);
      try { await sysStats.startSlowLane?.(undefined, generation); } catch { /* best effort */ }
      if (await cleanupStaleTelemetryStartup({ generation, timer })) return;
      telemetry.set(deviceId, {
        stop: async () => clearInterval(timer),
        sampleNow,
      });
      await sampleNow();
      return;
    }
    if (target?.synthetic || target?.backendKind === 'os') {
      let vendor = null;
      try {
          vendor = typeof vendorTelemetry.startFor === 'function'
          ? await vendorTelemetry.startFor(target, { owner: 'telemetry' })
          : await vendorTelemetry.start();
      } catch { vendor = null; }
      if (await cleanupStaleTelemetryStartup({ generation, vendor })) return;
      const sampleNow = async () => {
        let extra = {};
        // Synthetic/vendor lanes are physical secondary targets. The generic
        // fast lane is focused-adapter state, so it must never fill a missing
        // per-target sample and misattribute VRAM/utilization to this lane.
        try { extra = await sysStats.sampleForTarget?.(target) ?? {}; } catch { /* honest empty target fields */ }
        let sample = null;
        try { sample = vendor?.sample ? await vendor.sample() : null; } catch { sample = null; }
        if (generation !== telemetryGeneration) return false;
        emitTelemetry({
          t: Date.now(),
          deviceId,
          deviceKey: stableDeviceKey,
          deviceKeys: telemetryAliases ? [...new Set([stableDeviceKey, ...telemetryAliases].filter(Boolean))] : null,
          deviceName: target?.name ?? null,
          sessionGeneration: generation,
          // Precedence: OS utilization wins; a present vendor used-VRAM
          // wins with the OS value as fallback; the vendor fills
          // temp/clock/power and any other field the OS lacks.
          ...mergeSyntheticSample(extra, sample),
        });
        return true;
      };
      const timer = setInterval(() => { void sampleNow(); }, pollMs);
      try { await sysStats.startSlowLane?.(undefined, generation); } catch { /* best effort */ }
      if (await cleanupStaleTelemetryStartup({ generation, timer, vendor })) return;
      telemetry.set(deviceId, {
        stop: async () => {
          clearInterval(timer);
          try { await vendor?.close?.(); } catch { /* best effort */ }
        },
        sampleNow,
      });
      // Synthetic AMD/NVIDIA rows use the vendor/OS lane rather than
      // TelemetryService, so explicitly publish the first composed sample
      // before the first timer tick as well.
      await sampleNow();
      return;
    }
    const svc = new TelemetryService(backend, deviceId, { pollMs, immediate: true });
    let lastTelemetryError = null;
    // M4-D2: the pushed sample carries the system stats (CPU util/freq/
    // temp + GPU memory) - the injected sysStats adapter. M17g: the push
    // handler samples the FAST lane per tick (ms-fast native reads:
    // GetSystemTimes / MSR / GlobalMemoryStatusEx - NEVER the slow
    // PowerShell query) and emits IMMEDIATELY with the merged cache
    // (fast ?? slow); the slow CIM query runs DECOUPLED on the adapter's
    // own background timer (startSlowLane below), refreshing the
    // remaining OS-counter fields (gpuMemUsedBytes/gpuUtilPct/cpuFreqMhz
    // + the MSR-less WMI temp/power fallbacks) into the shared cache.
    // The mock adapter returns fixed values; the real adapter degrades
    // per-field to null (honest '-' in the UI).
    // M4-I (D2 - merge precedence): the DEVICE telemetry wins -
    // { ...extra, ...sample } - DEFENSIVE: today the field sets share zero
    // keys (N1), but an injected colliding field must never let an OS
    // stat overwrite the device's IGCL reading (igcl-wins; pinned by the
    // injected-collision unit test).
    // M14/M17g: the sample CARRIES the used-RAM-bytes field from the
    // sysStats adapter's FAST lane (the M17g move - the emit-site
    // composition is replaced by the fast-lane field; the fixture's
    // memoryUsedBytes 12400000000 rides the push while the null-returning
    // mock detector stays unrun).
    svc.onSample(async (sample) => {
      let extra = {};
      try {
        extra = await sysStats.sampleFast();
      } catch {
        // a stats failure must never break the telemetry push
        extra = {};
      }
      const gpuUtil = await sampleAuthoritativeGpuUtil(target);
      if (generation !== telemetryGeneration) return;
      const merged = mergeIntelTelemetryGpuUtil(extra, sample, gpuUtil);
      emitTelemetry({
        deviceId,
        deviceKey: stableDeviceKey,
        deviceKeys: telemetryAliases ? [...new Set([stableDeviceKey, ...telemetryAliases].filter(Boolean))] : null,
        deviceName: target?.name ?? null,
        sessionGeneration: generation,
        ...merged,
      });
    });
    // B390/Battlemage driver builds can report the Intel power-telemetry
    // surface as unavailable even though the OS performance counters remain
    // usable. Keep the selected device alive and publish those honest OS
    // fields instead of suppressing the entire Monitoring stream until the
    // next successful IGCL read. IGCL fields (temperature/clock/power) are
    // never fabricated by this fallback and remain '-' when unsupported.
    svc.onPollError((error) => {
      const detail = error instanceof Error ? error.message : String(error);
      if (detail !== lastTelemetryError) {
        lastTelemetryError = detail;
        console.warn(`[telemetry] Intel device ${deviceId} poll degraded: ${detail}`);
      }
      void (async () => {
        let extra = {};
        try { extra = await sysStats.sampleFast(); } catch { /* honest empty OS fields */ }
        if (generation !== telemetryGeneration) return;
        emitTelemetry({
          t: Date.now(),
          deviceId,
          deviceKey: stableDeviceKey,
          deviceKeys: telemetryAliases ? [...new Set([stableDeviceKey, ...telemetryAliases].filter(Boolean))] : null,
          deviceName: target?.name ?? null,
          sessionGeneration: generation,
          ...extra,
        });
      })();
    });
    await svc.start();
    if (generation !== telemetryGeneration) {

      await svc.stop();
      return;
    }
    // M17g: the slow lane starts WITH the telemetry session (the
    // background PowerShell cadence; the idempotent start in the adapter
    // keeps ONE timer across the sessions - stopped with stopAllTelemetry).
    try { await sysStats.startSlowLane?.(undefined, generation); } catch { /* best effort */ }
    if (await cleanupStaleTelemetryStartup({ generation, service: svc })) return;
    telemetry.set(deviceId, svc);
  };

  // The Advanced Overlay can be opened before the main renderer has reached
  // its normal telemetry-start call (for example while the app is hidden in
  // the tray). Keep that panel self-sufficient by allowing its snapshot read
  // to bring up the same selected-device lane. Serialize this with the main
  // renderer's start so two concurrent callers can never create competing
  // TelemetryService instances for one device.
  const telemetryStarting = new Map();
  // Readiness only needs to wait until a selected lane has chosen/applied its
  // target. Waiting for the whole startup promise could couple Arc Sleep to a
  // slow or stalled first telemetry sample.
  const telemetryTargetStarting = new Map();
  let telemetryTargetHandoff = null;
  const settleTelemetryTargetStarts = ({ includeHandoff = true } = {}) => {
    const entries = [...telemetryTargetStarting.entries()];
    for (const [id, entry] of entries) {
      if (!entry || telemetryTargetStarting.get(id) !== entry) continue;
      if (!includeHandoff && entry === telemetryTargetHandoff) continue;
      entry.settle();
    }
  };
  const settleTelemetryTargetHandoff = () => telemetryTargetHandoff?.settle();
  const holdTelemetryTargetReadinessForHandoff = (expectReplacement) => {
    if (!expectReplacement) {
      settleTelemetryTargetStarts();
      return;
    }
    settleTelemetryTargetStarts({ includeHandoff: false });
    if (telemetryTargetHandoff && [...telemetryTargetStarting.values()].includes(telemetryTargetHandoff)) return;
    const key = Symbol('telemetry-target-handoff');
    let resolveHandoff;
    const promise = new Promise((resolve) => { resolveHandoff = resolve; });
    const entry = { promise, settle: () => {} };
    entry.settle = () => {
      if (telemetryTargetStarting.get(key) === entry) telemetryTargetStarting.delete(key);
      if (telemetryTargetHandoff === entry) telemetryTargetHandoff = null;
      resolveHandoff();
    };
    telemetryTargetHandoff = entry;
    telemetryTargetStarting.set(key, entry);
    // The declared replacement start (including null-device mode) or global
    // telemetry teardown releases this barrier; IPC latency cannot expire it.
  };
  const startTelemetry = async (deviceId, refreshExisting = true, completesHandoff = false) => {
    if (telemetryTargetHandoff && !completesHandoff) return;
    const active = telemetry.get(deviceId);
    if (active) {
      if (completesHandoff) {
        const selectedTarget = telemetrySelectedTargets.get(deviceId);
        try { await sysStats.setTarget?.(selectedTarget ?? null); } catch { /* selected target restore is best effort */ }
        settleTelemetryTargetHandoff();
      }
      // M151: a secondary renderer may have started this shared lane before
      // the main dashboard installed its listener. Re-sample an existing
      // native lane so the current consumer receives a fresh composed sample;
      // synthetic/vendor lanes have no sampleNow seam and keep their timer.
      if (refreshExisting) {
        try { await active.sampleNow?.(); } catch { /* retain the live lane */ }
      }
      return;
    }
    const pending = telemetryStarting.get(deviceId);
    if (pending) {
      if (completesHandoff) settleTelemetryTargetHandoff();
      return pending;
    }
    // Starting a different selected-device lane advances the shared telemetry
    // generation, making older pending lookups stale. Release their readiness
    // barriers now so readiness can wait on the newly inserted current lane.
    settleTelemetryTargetStarts({ includeHandoff: false });
    if (completesHandoff) settleTelemetryTargetHandoff();
    let resolveTargetSelection;
    const targetSelection = new Promise((resolve) => { resolveTargetSelection = resolve; });
    const targetEntry = { promise: targetSelection, settle: () => {} };
    targetEntry.settle = () => {
      if (telemetryTargetStarting.get(deviceId) === targetEntry) telemetryTargetStarting.delete(deviceId);
      resolveTargetSelection();
    };
    telemetryTargetStarting.set(deviceId, targetEntry);
    const start = (async () => {
      try {
        await startTelemetryLane(deviceId, targetEntry.settle);
      } finally {
        // A lane can exit before target lookup (stop, failure, or missing
        // target adapter); readiness must still proceed for the adapter.
        if (!initialTelemetrySelectionReady) {
          try { await sysStats.setTarget?.(null); } catch { /* failed initial selection clears best effort */ }
          markInitialTelemetrySelectionReady();
        }
        targetEntry.settle();
      }
    })();
    telemetryStarting.set(deviceId, start);
    try {
      await start;
    } finally {
      if (telemetryStarting.get(deviceId) === start) telemetryStarting.delete(deviceId);
    }
  };
  /**
   * Start the Basic Overlay's secondary GPU lanes. These lanes deliberately
   * do not replace the main selected-device service or the shared OS-stats
   * target; they publish only the secondary adapter's own readings.
   */
  const startOverlayTelemetry = async (requests = []) => {
    const generation = ++overlayTelemetryGeneration;
    await stopOverlayTelemetry();
    let pollMs = OVERLAY_POLL_MS_DEFAULT;
    try {
      const s = await store.loadSettings();
      pollMs = clampOverlayPollMs(s.overlayPollMs);
    } catch { /* retain the default cadence */ }
    if (generation !== overlayTelemetryGeneration) return;
    // Slice B (F2): secondary overlay lanes share the one sys-stats GPU
    // lane, so they apply the same effective cadence (idempotent there).
    try { sysStats.setGpuUtilLaneCadenceMs?.(pollMs); } catch { /* best effort */ }
    const devices = await backend.listDevices();
    if (generation !== overlayTelemetryGeneration) return;
    const wantedRequests = Array.isArray(requests) ? requests : [];
    const wanted = devices
      .filter((device) => {
        const aliases = [
          device.deviceKey,
          ...(Array.isArray(device.deviceKeys) ? device.deviceKeys : []),
          deviceHardwareKey(device),
        ].filter((key) => typeof key === 'string' && key.length > 0);
        return wantedRequests.some((request) => {
          if (Number.isInteger(request)) return device.id === request;
          if (typeof request !== 'string') return false;
          return aliases.includes(request);
        });
      })
      .map((device) => device.id);
    for (const deviceId of wanted) {
      if (generation !== overlayTelemetryGeneration) return;
      const device = devices.find((entry) => entry.id === deviceId);
      const target = await backend.getDeviceTarget?.(deviceId);
      if (generation !== overlayTelemetryGeneration) return;
      const telemetryDeviceKey = target?.deviceKey
        ?? (Array.isArray(target?.deviceKeys) ? target.deviceKeys[0] : null)
        ?? device?.deviceKey
        ?? (Array.isArray(device?.deviceKeys) ? device.deviceKeys[0] : null)
        ?? deviceHardwareKey(device)
        ?? null;
      const telemetryDeviceKeys = [...new Set([
        telemetryDeviceKey,
        ...(Array.isArray(target?.deviceKeys) ? target.deviceKeys : []),
        ...(Array.isArray(device?.deviceKeys) ? device.deviceKeys : []),
      ].filter((key) => typeof key === 'string' && key.length > 0))];
      const telemetryDeviceAliases = telemetryDeviceKeys.length > 0 ? telemetryDeviceKeys : null;
      // Register every physical target before choosing its telemetry source.
      // Synthetic AMD/NVIDIA lanes use vendor samples for vendor-specific
      // fields, but generic VRAM/utilization counters still come from the
      // per-adapter sysStats record.
      try { sysStats.registerTarget?.(target); } catch { /* per-target stats registration is best effort */ }
      if (lhmTelemetry) {
        const sampleNow = async () => {
          if (generation !== overlayTelemetryGeneration) return false;
          const hybrid = await composeHybridTelemetry(target);
          if (generation !== overlayTelemetryGeneration) return false;
          emitTelemetry({
            t: Date.now(),
            deviceId,
            deviceKey: telemetryDeviceKey,
            deviceKeys: telemetryDeviceAliases,
            deviceName: target?.name ?? device?.name ?? null,
            sessionGeneration: telemetryGeneration,
            ...(hybrid ?? {}),
          });
          return true;
        };
        const timer = setInterval(() => { void sampleNow(); }, pollMs);
        try { await sysStats.startSlowLane?.(undefined, telemetryGeneration); } catch { /* best effort */ }
        if (generation !== overlayTelemetryGeneration) {
          clearInterval(timer);
          return;
        }
        overlayTelemetry.set(deviceId, {
          stop: async () => clearInterval(timer),
          sampleNow,
        });
        await sampleNow();
        continue;
      }
      if (target?.synthetic || target?.backendKind === 'os') {
        // renderer's vendor singleton must never be rebound by this lane.
        const vendorLane = typeof vendorTelemetryFactory === 'function'
          ? vendorTelemetryFactory({ sysinfo, target })
          : createVendorTelemetry({ sysinfo });
        let vendor = null;
        try {
          vendor = typeof vendorLane.startFor === 'function'
            ? await vendorLane.startFor(target, { owner: 'overlay' })
            : await vendorLane.start();
        } catch { vendor = null; }
        if (generation !== overlayTelemetryGeneration) {
          try { await vendorLane.close?.(); } catch { /* stale lane */ }
          return;
        }
        const timer = setInterval(() => {
          void (async () => {
            if (generation !== overlayTelemetryGeneration) return;
            let extra = {};
            try {
              extra = await sysStats.sampleForTarget?.(target) ?? {};
            } catch { /* honest empty OS fields */ }
            let sample = null;
            try { sample = vendor?.sample ? await vendor.sample() : null; } catch { sample = null; }
            if (generation !== overlayTelemetryGeneration) return;
            // Precedence: OS utilization wins; a present vendor used-VRAM
            // wins with the OS value as fallback; the vendor fills
            // temp/clock/power and any other field the OS lacks.
            const merged = mergeSyntheticSample(extra, sample);
            emitTelemetry({
              t: Date.now(),
              deviceId,
              deviceKey: telemetryDeviceKey,
              deviceKeys: telemetryDeviceAliases,
              deviceName: target?.name ?? device?.name ?? null,
              sessionGeneration: telemetryGeneration,
              ...merged,
            });
          })();
        }, pollMs);
        overlayTelemetry.set(deviceId, {
          stop: async () => {
            clearInterval(timer);
            try { await vendorLane.close?.(); } catch { /* best effort */ }
          },
        });
        continue;
      }
      const svc = new TelemetryService(backend, deviceId, { pollMs, immediate: true });
      svc.onSample(async (sample) => {
        if (generation !== overlayTelemetryGeneration) return;
        let extra = {};
        try {
          extra = await sysStats.sampleForTarget?.(target) ?? {};
        } catch { /* honest empty OS fields */ }
        const gpuUtil = await sampleAuthoritativeGpuUtil(target);
        if (generation !== overlayTelemetryGeneration) return;
        const merged = mergeIntelTelemetryGpuUtil(extra, sample, gpuUtil);
        emitTelemetry({
          deviceId,
          deviceKey: telemetryDeviceKey,
          deviceKeys: telemetryDeviceAliases,
          deviceName: target?.name ?? device?.name ?? null,
          sessionGeneration: telemetryGeneration,
          ...merged,
        });
      });
      try {
        if (generation !== overlayTelemetryGeneration) {
          await svc.stop();
          return;
        }
        await svc.start();
        if (generation !== overlayTelemetryGeneration) {
          await svc.stop();
          return;
        }
        overlayTelemetry.set(deviceId, svc);
      } catch {
        try { await svc.stop(); } catch { /* best effort */ }
      }
    }
    // Secondary lanes can be the first telemetry consumer (for example when
    // the main window is still loading). Their registrations must seed the
    // shared per-target slow caches themselves; the main lane remains free to
    // share this idempotent timer later.
    if (wanted.length > 0) {
      try { await sysStats.startSlowLane?.(undefined, telemetryGeneration); } catch { /* best effort */ }
    }
  };

  const requestOverlayTelemetry = async (payload) => {
    const isObject = payload && typeof payload === 'object' && !Array.isArray(payload);
    const owner = isObject && typeof payload.owner === 'string' && payload.owner.trim().length > 0
      ? payload.owner.trim()
      : 'legacy';
    const requests = Array.isArray(payload)
      ? payload
      : isObject && Array.isArray(payload.deviceKeys) ? payload.deviceKeys : null;
    if (!requests || requests.some((value) => !(
      (Number.isInteger(value) && value >= 0)
      || (typeof value === 'string' && value.length > 0 && value.length <= 256)
    ))) {
      throw new Error('overlay telemetry request must contain device keys or non-negative device ids');
    }
    overlayTelemetryOwners.set(owner, [...new Set(requests)]);
    // Serialize stop/start reconciliation. Both renderers can publish a
    // selection at once; each request then sees the latest owner sets and the
    // last call cannot tear down a newer lane halfway through startup.
    const reconcile = overlayTelemetryRequestQueue
      .catch(() => {})
      .then(async () => {
        const union = [...new Set([...overlayTelemetryOwners.values()].flat())];
        await startOverlayTelemetry(union);
      });
    overlayTelemetryRequestQueue = reconcile.catch(() => {});
    return reconcile;
  };

  // The RTSS HUD has no renderer that can request its secondary GPU lanes.
  // Keep the old owner/reconciliation mechanism as the single lane manager,
  // but drive it from the persisted RTSS selection whenever the HUD is on.
  // The main selected GPU is intentionally left to its normal telemetry lane
  // so the native publisher never creates a duplicate service for it.
  const syncRtssOverlayTelemetry = async (settings, lifecycle = rtssOverlayLifecycle, syncGeneration = rtssOverlaySyncGeneration) => {
    if (!rtssOverlay
      || lifecycle !== rtssOverlayLifecycle
      || syncGeneration !== rtssOverlaySyncGeneration) return;
    const aliasesOf = (device) => [
      device?.deviceKey,
      ...(Array.isArray(device?.deviceKeys) ? device.deviceKeys : []),
      deviceHardwareKey(device),
      Number.isInteger(device?.id) ? `id:${device.id}` : null,
    ].filter((key) => typeof key === 'string' && key.length > 0);
    let devices = null;
    try {
      devices = await backend.listDevices();
      if (!Array.isArray(devices)) devices = [];
    } catch {
      // Keep the currently running native lanes when inventory is transiently
      // unavailable; a failed read must not erase valid OSD telemetry.
    }
    if (lifecycle !== rtssOverlayLifecycle || syncGeneration !== rtssOverlaySyncGeneration) return;
    if (Array.isArray(devices)) {
      try {
        devices = await resolveOverlayDeviceOrder(backend, devices);
      } catch {
        // A display probe is optional. Keep the inventory order if the probe
        // itself fails; telemetry identity and routing remain unchanged.
      }
      if (lifecycle !== rtssOverlayLifecycle || syncGeneration !== rtssOverlaySyncGeneration) return;
      const knownOrder = devices.flatMap(aliasesOf);
      const knownGroups = devices.map(aliasesOf);
      rtssOverlay.setKnownDeviceKeys?.([...new Set(knownOrder)], knownOrder, knownGroups);
    }
    if (settings?.overlayEnabled !== true || settings?.overlayRenderer === 'arcpower') {
      overlayTelemetryOwners.delete('rtss');
    } else {
      if (!Array.isArray(devices)) return;
      const requested = Array.isArray(settings.overlayDeviceKeys)
        ? settings.overlayDeviceKeys.filter((key) => typeof key === 'string' && key.length > 0)
        : null;
      let selected = requested && requested.length > 0
        ? devices.filter((device) => {
            return aliasesOf(device).some((key) => requested.includes(key));
          })
        : devices;
      // Match the renderer's stale-key behavior: an explicit selection that
      // no longer matches inventory falls back to all currently visible GPUs.
      if (selected.length === 0) selected = devices;
      // Durable identity wins over the session id. The numeric id can be
      // reused after an inventory refresh, which previously caused the main
      // lane to be excluded from the wrong GPU's RTSS reconciliation and
      // made GPU1/GPU2 values appear to swap.
      const mainDeviceByKey = typeof settings.deviceKey === 'string' && settings.deviceKey.length > 0
        ? devices.find((device) => aliasesOf(device).includes(settings.deviceKey))
        : null;
      const mainDevice = mainDeviceByKey ?? devices.find((device) => (
        Number.isInteger(settings.deviceId) && device?.id === settings.deviceId
      )) ?? null;
      const keys = selected
        .filter((device) => !mainDevice || device?.id !== mainDevice.id)
        .map((device) => device?.deviceKey
          ?? (Array.isArray(device?.deviceKeys) ? device.deviceKeys[0] : null)
          ?? deviceHardwareKey(device) ?? (
          Number.isInteger(device?.id) ? `id:${device.id}` : null
        ))
        .filter((key) => typeof key === 'string' && key.length > 0);
      overlayTelemetryOwners.set('rtss', [...new Set(keys)]);
    }
    if (lifecycle !== rtssOverlayLifecycle || syncGeneration !== rtssOverlaySyncGeneration) return;
    const union = [...new Set([...overlayTelemetryOwners.values()].flat())];
    await startOverlayTelemetry(union);
  };
  const requestRtssOverlaySync = (settings) => {
    if (nativeTelemetry) return Promise.resolve();
    const syncGeneration = ++rtssOverlaySyncGeneration;
    return syncRtssOverlayTelemetry(settings, rtssOverlayLifecycle, syncGeneration);
  };

  // M152: the main process assigns the holder after IPC registration. If a
  // renderer starts a lane during that window, its initial optional calls are
  // intentionally empty; once the adapter lands, reconcile the live session
  // without creating a second timer or orphaning the existing service.
  reconcileSysStatsReady = async () => {
    if (telemetry.size === 0 && overlayTelemetry.size === 0 && telemetryStarting.size === 0) return;
    try { await sysStats.startSlowLane?.(undefined, telemetryGeneration); } catch { /* best effort */ }
    // Slice B (F2): a lane that started before the sys-stats holder landed
    // applied its cadence to a no-op seam - re-apply the stored cadence now
    // that the real adapter owns the GPU timer.
    try {
      const s = await store.loadSettings();
      sysStats.setGpuUtilLaneCadenceMs?.(clampOverlayPollMs(s.overlayPollMs));
    } catch { /* best effort */ }
    await Promise.all([...telemetry.values()].map(async (service) => {
      try { await service.sampleNow?.(); } catch { /* retain the live lane */ }
    }));
  };

  const stopAllTelemetry = async () => {
    rtssOverlayLifecycle += 1;
    rtssOverlaySyncGeneration += 1;
    try { await stabilityService?.stop?.(); } catch { /* close the run honestly on teardown */ }
    telemetryGeneration += 1;
    settleTelemetryTargetStarts();
    telemetrySelectedTargets.clear();
    if (!initialTelemetrySelectionReady) {
      try { await sysStats.setTarget?.(null); } catch { /* teardown selection clear is best effort */ }
      markInitialTelemetrySelectionReady();
    }
    overlayTelemetryGeneration += 1;
    overlayTelemetryOwners.clear();
    // A startup can still be waiting on inventory/sysinfo when teardown
    // arrives. Do not let a later snapshot read join that invalidated promise
    // instead of starting a fresh lane for the current panel.
    telemetryStarting.clear();
    for (const svc of telemetry.values()) {
      try { await svc.stop(); } catch { /* best effort */ }
    }
    telemetry.clear();
    latestTelemetry.clear();
    // M17g: the slow lane is tied to the telemetry session lifecycle -
    // stopped with stopAllTelemetry (the background PowerShell cadence
    // must not outlive the last push; an in-flight query finishes on its
    // own - no new tick starts).
    try { await sysStats.stopSlowLane?.(); } catch { /* best effort */ }
    await stopOverlayTelemetry();
  };

  const hasWaiverNotSet = (result) => Object.values(result?.perControl ?? {})
    .some((p) => p?.errorCode === 'waiver-not-set');

  /**
   * M4-D (PERMANENT acceptance): ONE apply attempt through the
   * elevation-aware worker or the in-process routed core, with the silent
   * waiver re-set + single retry. When the driver answers waiver-not-set
   * AND the persisted acceptance is true (settings.json - the user's
   * permanent consent), MAIN silently re-sets the driver waiver
   * (runner.waiverAccept / backend.setWaiverAccepted - elevated) and
   * retries the apply ONCE; the FIRST attempt is never surfaced as a
   * failure to the renderer. Exactly one retry - a second waiver-not-set
   * returns the retry's envelope as-is. An unaccepted store keeps the
   * current behavior (no auto re-set - the renderer's dialog flow handles
   * it). persistWaiverLost is REMOVED: the store never flips to false on a
   * driver refusal.
   * M4O: a profileApply carries the flag through BOTH branches - the
   * worker request gains it (the worker skips the stock gate) and the
   * in-process executeApply clamps against the driver's TRUE limits.
   * M17c (round-3 N1): EVERY attempt records into the session
   * refused-ceiling store via the backend's SHARED recording helper
   * (recordApplyRefusals - never a throw). The attempted settings source:
   * the WORKER envelope's `refused` map (the worker's own clamped values -
   * the parent's pre-delegation clamp may differ from the worker's caps),
   * else the parent's clamped `settings` (the in-process path - the value
   * executeApply actually attempted). GATE refusals (ocModeRefused /
   * extendedUnavailable - config refusals, NOT driver ceiling refusals)
   * never record - the store must only degrade on a driver 'out-of-range'.
   * @param {{ deviceId: number, settings: object, caps: object, ocMode: 'stock'|'advanced', profileApply?: boolean }} req
  */
  const runApply = async ({ deviceId, settings, caps, ocMode, profileApply, expectedTarget = null }) => {
    const normalizeApply = (out) => withCapabilityFlags(out);
    // Resolve the durable target first. The capability payload is a renderer
    // snapshot and older sessions can carry a null deviceKey even though the
    // authoritative inventory row is keyed. Extended writes must use that
    // row key or the bundled runtime will reject the request before writing.
    const target = expectedTarget
      ? await backend.getDeviceTarget(deviceId, expectedTarget.deviceKey, expectedTarget.physicalTarget)
      : typeof backend.getTarget === 'function'
      ? await backend.getTarget(deviceId)
      : typeof backend.getDeviceTarget === 'function'
        ? await backend.getDeviceTarget(deviceId, null)
        : typeof backend.listDevices === 'function'
          ? (await backend.listDevices()).find((device) => device.id === deviceId) ?? null
          : null;
    const deviceKey = expectedTarget?.deviceKey ?? (typeof target?.deviceKey === 'string'
      ? target.deviceKey
      : typeof caps?.deviceKey === 'string'
        ? caps.deviceKey
        : null);
    const physicalTarget = expectedTarget?.physicalTarget ?? physicalTargetOf(target);
    const recordRefusals = async (envelope) => {
      // M17c (step-4 N2): record the CLAMPED attempted values - the value
      // the driver actually saw. The apply-settings handler already
      // pre-clamps `settings` with the same ranges, so this re-clamp is
      // idempotent for today's callers; it makes the recording contract
      // self-contained (a direct runApply caller can never record a
      // pre-clamp value whose snap lands above the caps max and no-ops in
      // mergeIntoRanges).
      const attempted = envelope?.refused ?? envelope?.result?.refused
        ?? clampSettings(settings, profileApply === true ? extendedRangesFor(caps) : caps.ranges);
      await recordApplyRefusalsSafely(backend, deviceId, envelope, attempted, {
        ranges: caps?.ranges ?? null,
        deviceKey,
        physicalTarget,
      });
    };
    const rememberAcceptedTemperature = (envelope) => {
      const cacheKey = acceptedTemperatureKey(deviceId, deviceKey, physicalTarget);
      // A standard-range write/reset supersedes a previously accepted
      // extended setpoint. Do not let a stale 112 C value reappear after the
      // user returns the control to the normal 90 C range.
      if (Number.isFinite(settings?.tempLimitC) && settings.tempLimitC <= 90) {
        acceptedTemperatureLimits.delete(cacheKey);
        oldIgcl?.clearAcceptedTemperatureLimitC?.(deviceId, deviceKey, physicalTarget);
      }
      const per = envelope?.result?.perControl?.tempLimitC;
      const value = Number(per?.readBackValue);
      if (per?.ok === true && Number.isFinite(value) && value > 0) {
        acceptedTemperatureLimits.set(cacheKey, value);
      }
    };
    const attempt = async (waiverAccepted) => {
      // Resume keeps its original physical proof through the capability reads
      // and the final dispatch. Re-deriving proof from a numeric ID here could
      // authorize a different adapter after an inventory transition.
      if (expectedTarget) await backend.assertDeviceTarget(deviceId, deviceKey, physicalTarget);
      if (applyRunner?.needsWorker?.()) {
        // M17c (step-4 N6): the parent-resolved limits-key rides the worker
        // request - the worker's gate thresholds must match the parent's
        // (the worker's own caps decode the subsystem only; on a laptop the
        // parent's portable branch could differ).
        let out;
        try {
          out = await applyRunner.apply({
            deviceId,
            deviceKey,
            physicalTarget,
            settings,
            waiverAccepted,
            ocMode,
            profileApply,
            limitsKey: { pciDeviceId: caps.pciDeviceId ?? null, aibVendor: caps.aibVendor ?? null, aibModel: caps.aibModel ?? null },
          });
        } catch (error) {
          if (Number.isFinite(settings?.tempLimitC)) await markTemperatureRefusalCacheUnavailable(backend, error);
          throw error;
        }
        // S2 G2 mirror: when the driver lost the waiver, the worker's
        // per-control results carry waiver-not-set. Clear the parent-side
        // in-memory flag so getCapabilities reports unaccepted and the
        // dialog re-shows - the wedge (stale-true parent flag with failing
        // applies) must never happen.
        const normalized = normalizeApply(out);
        await recordRefusals(normalized);
        rememberAcceptedTemperature(normalized);
        if (hasWaiverNotSet(normalized.result)) await backend.restoreWaiverState(deviceId, false);
        return normalized;
      }
      let applied;
      try {
        applied = await executeApply({ backend, oldIgcl, deviceId, deviceKey, physicalTarget, settings, opts: { profileApply, waiverAccepted }, ocMode, sysmanPowerLimits });
      } catch (error) {
        if (Number.isFinite(settings?.tempLimitC)) await markTemperatureRefusalCacheUnavailable(backend, error);
        throw error;
      }
      const normalized = normalizeApply(applied);
      await recordRefusals(normalized);
      rememberAcceptedTemperature(normalized);
      return normalized;
    };
    const first = await attempt(caps.waiverAccepted === true);
    if (!hasWaiverNotSet(first.result) || applyStateMayHaveChanged(first.result)) {
      return normalizeApply({ result: first.result, state: first.state, ...(first.extendedUnavailable === true ? { extendedUnavailable: true } : {}), ...(first.extendedUnavailablePartial === true ? { extendedUnavailablePartial: true } : {}) });
    }
    let persistedAccepted = false;
    try {
      persistedAccepted = (await store.loadSettings()).waiverAccepted === true;
    } catch {
      // degraded: no auto re-set (an unreadable store must not silently
      // accept anything).
    }
    if (!persistedAccepted) {
      // Unaccepted store: current behavior - the renderer's dialog flow
      // re-prompts and re-applies.
      return normalizeApply({ result: first.result, state: first.state, ...(first.extendedUnavailable === true ? { extendedUnavailable: true } : {}), ...(first.extendedUnavailablePartial === true ? { extendedUnavailablePartial: true } : {}) });
    }
    // M4-D: silent re-set + retry ONCE. A declined re-set (UAC) surfaces the
    // FIRST attempt's envelope - never a fake success, never a crash.
    try {
      if (applyRunner?.needsWorker?.()) {
          await applyRunner.waiverAccept(deviceId, deviceKey, physicalTarget);
        await backend.restoreWaiverState(deviceId, true);
      } else {
        await backend.setWaiverAccepted(deviceId);
      }
    } catch {
      return normalizeApply({ result: first.result, state: first.state, ...(first.extendedUnavailable === true ? { extendedUnavailable: true } : {}), ...(first.extendedUnavailablePartial === true ? { extendedUnavailablePartial: true } : {}) });
    }
    const retry = await attempt(true);
    return normalizeApply({ result: retry.result, state: retry.state, ...(retry.extendedUnavailable === true ? { extendedUnavailable: true } : {}), ...(retry.extendedUnavailablePartial === true ? { extendedUnavailablePartial: true } : {}) });
  };

  // Resolve a session id to its durable physical adapter identity. The
  // unified inventory exposes getDeviceTarget, while direct test/mock
  // backends may only expose getTarget or listDevices. Keeping this fallback
  // here makes per-GPU tuning mode persistence work through the same IPC
  // contract in every backend shape.
  const modeTarget = async (deviceId) => {
    if (typeof backend.getDeviceTarget === 'function') {
      return backend.getDeviceTarget(deviceId);
    }
    if (typeof backend.getTarget === 'function') {
      return backend.getTarget(deviceId);
    }
    if (typeof backend.listDevices === 'function') {
      return (await backend.listDevices()).find((device) => device.id === deviceId) ?? null;
    }
    return null;
  };

  // Read a per-adapter mode only through aliases that uniquely identify one
  // writable physical row in the current inventory. Multiple saved modes on
  // the same refined identity are a conflict, not a reason to pick one.
  const persistedDeviceMode = async (target, settings) => {
    if (!target || target.identityAmbiguous === true || target.synthetic === true || target.backendKind === 'os') {
      return { mode: null, conflict: false, aliases: [], identityStale: true };
    }
    let devices = [];
    let inventoryAvailable = typeof backend.listDevices === 'function';
    if (inventoryAvailable) {
      try { devices = await backend.listDevices(); }
      catch { return { mode: null, conflict: false, aliases: [], identityStale: true }; }
      const sessionMatches = devices.filter((device) => device?.id === target.id);
      if (sessionMatches.length !== 1
        || sessionMatches[0]?.identityAmbiguous === true
        || sessionMatches[0]?.synthetic === true
        || sessionMatches[0]?.backendKind === 'os'
        || !physicalTargetMatches(sessionMatches[0], target, devices)) {
        return { mode: null, conflict: false, aliases: [], identityStale: true };
      }
    }
    const freshTarget = inventoryAvailable ? devices.find((device) => device.id === target.id) : target;
    const aliases = new Set([target.deviceKey, ...(Array.isArray(target.deviceKeys) ? target.deviceKeys : []),
      freshTarget?.deviceKey, ...(Array.isArray(freshTarget?.deviceKeys) ? freshTarget.deviceKeys : [])]
      .filter((key) => typeof key === 'string' && key.length > 0));
    const ambiguousSavedAlias = [...aliases].some((key) => {
      if (!OC_MODES.includes(settings?.ocModes?.[key])) return false;
      if (!inventoryAvailable) return key !== target.deviceKey;
      const matches = devices.filter((device) => device?.deviceKey === key || device?.deviceKeys?.includes?.(key));
      return matches.length !== 1 || matches[0]?.id !== target.id
        || matches[0]?.identityAmbiguous === true || matches[0]?.synthetic === true || matches[0]?.backendKind === 'os';
    });
    const uniqueAliases = [...aliases].filter((key) => {
      // Legacy/mock backends may expose only the selected target. Its primary
      // key is the one exact identity assertion available; never infer any
      // secondary aliases without an inventory to check uniqueness against.
      if (!inventoryAvailable) return key === target.deviceKey;
      const matches = devices.filter((device) => device?.deviceKey === key || device?.deviceKeys?.includes?.(key));
      return matches.length === 1 && matches[0]?.id === target.id && matches[0]?.identityAmbiguous !== true
        && matches[0]?.synthetic !== true && matches[0]?.backendKind !== 'os';
    });
    const modes = [...new Set(uniqueAliases.map((key) => settings?.ocModes?.[key]).filter((mode) => OC_MODES.includes(mode)))];
    return {
      mode: modes.length === 1 ? modes[0] : null,
      conflict: modes.length > 1 || ambiguousSavedAlias,
      ambiguousAlias: ambiguousSavedAlias,
      aliases: uniqueAliases,
      identityStale: false,
    };
  };

  // Resolve a Game Profile assignment by stable physical identity. The
  // legacy null-key assignment may still follow the persisted focused GPU;
  // keyed assignments must never fall back to an ordinal device id.
  const gameProfileTarget = async (deviceKey, persisted) => {
    let devices = [];
    try { devices = typeof backend.listDevices === 'function' ? await backend.listDevices() : []; } catch { devices = []; }
    if (typeof deviceKey === 'string' && deviceKey.length > 0) {
      const matches = devices.filter((device) => device?.synthetic !== true
        && device?.backendKind !== 'os'
        && device?.identityAmbiguous !== true
        && (device?.deviceKey === deviceKey || (Array.isArray(device?.deviceKeys) && device.deviceKeys.includes(deviceKey))));
      return matches.length === 1 ? matches[0] : null;
    }
    if (Number.isInteger(persisted?.deviceId) && persisted.deviceId >= 0) {
      const match = devices.find((device) => device?.id === persisted.deviceId
        && device?.synthetic !== true && device?.backendKind !== 'os' && device?.identityAmbiguous !== true);
      return match ?? null;
    }
    return null;
  };

  const applyGameProfileDriverScope = async ({ target, exePath, settings = {}, enabled = false } = {}) => {
    const targetDeviceId = Number.isInteger(target?.id) ? target.id : null;
    const isolated = typeof applyRunner?.gameProfileApplyIsolated === 'function';
    if (targetDeviceId === null || (!isolated && typeof backend.setGameProfileSettings !== 'function')) {
      return {
        ok: false,
        skipped: true,
        errorCode: 'unsupported',
        message: 'the selected graphics adapter cannot apply per-game driver settings',
      };
    }
    try {
      return isolated
        ? await applyRunner.gameProfileApplyIsolated({
          deviceId: targetDeviceId,
          deviceKey: target?.deviceKey ?? null,
          physicalTarget: physicalTargetOf(target),
          exePath,
          settings,
          enabled: enabled === true,
        })
        : await backend.setGameProfileSettings(targetDeviceId, exePath, settings, enabled === true);
    } catch (err) {
      return { ok: false, errorCode: 'io-failed', message: err instanceof Error ? err.message : String(err) };
    }
  };

  // M188c: the Stability Lab consumes the same main-owned telemetry lane as
  // Monitoring. It captures the durable key at start and never routes by a
  // renderer numeric id. Tests may inject a complete service; the default
  // adapter keeps the production path Electron-free and deterministic.
  if (!stabilityService) {
    stabilityService = createStabilityLabService({
      reportStore: labStore,
      workloadController: stabilityWorkload,
      wheaMonitor,
      resolveTarget: async (deviceKey) => {
        const devices = await backend.listDevices();
        const matches = devices.filter((device) => device?.deviceKey === deviceKey
          || (Array.isArray(device?.deviceKeys) && device.deviceKeys.includes(deviceKey)));
        if (matches.length !== 1) return null;
        const device = matches[0];
        const target = await backend.getDeviceTarget?.(device.id);
        return { ...(target ?? device), id: device.id, deviceKey: target?.deviceKey ?? device.deviceKey, name: device.name };
      },
      sampleTarget: async (target) => {
        if (!Number.isInteger(target?.id)) return { readError: 'selected device is unavailable' };
        // Refresh the main-owned lane so a run never reuses the renderer's
        // last snapshot as the current tick's sample.
        await startTelemetry(target.id, true);
        const sample = latestTelemetry.get(target.id) ?? null;
        const targetKeys = new Set([
          target.deviceKey,
          ...(Array.isArray(target.deviceKeys) ? target.deviceKeys : []),
        ].filter((key) => typeof key === 'string' && key.length > 0));
        const sampleKey = typeof sample?.deviceKey === 'string' ? sample.deviceKey : null;
        // latestTelemetry is internally indexed by a session id, but that id
        // can be reused after an inventory refresh. Require the sample's own
        // durable identity to agree with the run target before exposing it
        // as evidence; an ordinal match alone is unsafe and degrades to an
        // honest unavailable sample.
        // The selected lane is already bound to `target.id`; some driver
        // paths omit a deviceKey on the composed sample. An omitted key is
        // therefore safe to inherit from that lane, while an explicit key
        // from another adapter remains a hard mismatch.
        const identityMatches = sample !== null && (sampleKey === null || targetKeys.has(sampleKey));
        const receivedAtMs = Date.now();
        let fpsSample = null;
        try {
          const laneSample = fpsLane ? await fpsLane.poll(target.id) : null;
          fpsSample = laneSample !== null ? laneSample : await fpsAdapter.poll(target.id);
        } catch { fpsSample = null; }
        let foregroundProcess = null;
        try { foregroundProcess = await foregroundApi.detectProcess?.() ?? null; } catch { foregroundProcess = null; }
        return {
          sample: identityMatches ? { ...sample, deviceKey: sample?.deviceKey ?? target.deviceKey, deviceKeys: sample?.deviceKeys ?? target.deviceKeys } : null,
          receivedAtMs,
          fpsSample,
          foregroundProcess,
          readError: identityMatches ? null : sample ? 'telemetry sample identity mismatch' : 'telemetry sample unavailable',
        };
      },
      settingsSnapshot: async (target) => backend.getCurrentSettings?.(target.id) ?? {},
      onStatus: (status) => emit('stability:status', status),
    });
  }

  const decorateGraphicsState = (baseState, rtssState) => {
    const state = baseState && typeof baseState === 'object' ? baseState : null;
    if (!state) return state;
    if (!rtssState?.ok) return { ...state, frameLimitSource: 'igcl', frameLimitLiveChange: state.frameLimitLiveChange === true };
    const limit = Number.isFinite(rtssState.limit) ? Math.max(0, Math.round(rtssState.limit)) : 0;
    return decorateRtssFrameLimitState(state, {
      enabled: rtssState.limiterEnabled !== false && limit > 0,
      value: limit > 0 ? limit : GRAPHICS_RTSS_FRAME_LIMIT_RANGE.default,
    });
  };

  const decorateRtssFrameLimitState = (baseState, frameLimit) => {
    const state = baseState && typeof baseState === 'object' ? baseState : {};
    return {
      ...state,
      supported: { ...(state.supported ?? {}), frameLimit: true },
      frameLimitRange: { ...GRAPHICS_RTSS_FRAME_LIMIT_RANGE },
      frameLimitSource: 'rtss',
      frameLimitLiveChange: true,
      values: {
        ...(state.values ?? {}),
        frameLimit: { ...frameLimit },
      },
    };
  };

  // A renderer can retain a numeric session ID across a GPU re-enumeration.
  // Reconcile selected Graphics/Arc Sleep operations through the persisted
  // durable key and verify the fresh backend target before using that ID.
  // Missing or ambiguous identities never fall back to an ordinal.
  const resolveSelectedGraphicsDevice = async (requestedId, expectedKey) => {
    if (expectedKey === undefined || expectedKey === null) {
      return { id: requestedId, target: await backend.getDeviceTarget?.(requestedId) };
    }
    if (typeof backend.listDevices !== 'function') {
      // Older focused adapters expose only a canonical target lookup. Accept
      // that narrow compatibility seam, but never use a potentially shared alias.
      const target = await backend.getDeviceTarget?.(requestedId);
      if (target?.identityAmbiguous !== true && target?.deviceKey === expectedKey) return { id: requestedId, target };
      throw new Error(`stale GPU target: cannot resolve selected device identity ${expectedKey}`);
    }
    const devices = await backend.listDevices();
    const matches = (Array.isArray(devices) ? devices : []).filter((device) =>
      device?.identityAmbiguous !== true
      && (device?.deviceKey === expectedKey
        || (Array.isArray(device?.deviceKeys) && device.deviceKeys.includes(expectedKey)))
      && Number.isInteger(device?.id));
    if (matches.length !== 1) {
      throw new Error(`stale GPU target: selected device identity ${expectedKey} is ${matches.length === 0 ? 'missing' : 'ambiguous'}`);
    }
    const match = matches[0];
    const target = await backend.getDeviceTarget?.(match.id);
    const targetMatchesKey = target?.deviceKey === expectedKey
      || (Array.isArray(target?.deviceKeys) && target.deviceKeys.includes(expectedKey));
    if (!target || target.identityAmbiguous === true || !targetMatchesKey) {
      throw new Error(`stale GPU target: device id ${match.id} could not verify ${expectedKey}`);
    }
    return { id: match.id, target };
  };

  const graphicsExpectedDeviceKey = async (requestedId, suppliedKey) => {
    if (suppliedKey !== undefined) {
      if (typeof suppliedKey !== 'string' || suppliedKey.trim().length === 0) {
        throw new Error('invalid GPU target: expected device key must be a nonempty string');
      }
      return suppliedKey;
    }
    let settings;
    try { settings = await store.loadSettings(); }
    catch { throw new Error('stale GPU target: unable to read the selected device identity'); }
    if (typeof settings?.deviceKey === 'string' && settings.deviceKey.length > 0) {
      if (Number.isInteger(settings.deviceId) && settings.deviceId !== requestedId) {
        throw new Error(`stale GPU target: selected device identity ${settings.deviceKey} does not match requested device id ${requestedId}`);
      }
      if (!Number.isInteger(settings.deviceId)) {
        throw new Error('stale GPU target: the saved device identity has no associated device id');
      }
      return settings.deviceKey;
    }
    if (typeof backend.resolvePhysicalTarget === 'function' && backend.kind !== 'mock') {
      throw new Error('stale GPU target: a stable selected device identity is required');
    }
    return null;
  };

  const selectedGraphicsDeviceId = async (requestedId) => {
    let settings = null;
    try { settings = await store.loadSettings(); } catch { /* retain existing backend identity checks */ }
    const expectedKey = settings?.deviceId === requestedId
      && typeof settings?.deviceKey === 'string' && settings.deviceKey.length > 0
      ? settings.deviceKey : null;
    return (await resolveSelectedGraphicsDevice(requestedId, expectedKey)).id;
  };

  const readGraphicsState = async (deviceId, { useRtss = true, rtssTimeoutMs = 0 } = {}) => {
    const baseState = await backend.getGraphicsSettings(deviceId);
    const arcSleepSnapshot = arcSleepController?.getSnapshot?.() ?? null;
    let selectedDeviceKey = null;
    try { selectedDeviceKey = (await store.loadSettings())?.deviceKey ?? null; } catch { /* base read remains available */ }
    let requestedDeviceKey = null;
    if (arcSleepSnapshot?.activeLimiter === 'igcl' && typeof backend.listDevices === 'function') {
      try {
        const matches = (await backend.listDevices()).filter((device) => device?.id === deviceId
          && device?.synthetic !== true && device?.backendKind !== 'os' && device?.identityAmbiguous !== true
          && typeof device?.deviceKey === 'string' && device.deviceKey.length > 0);
        if (matches.length === 1) requestedDeviceKey = matches[0].deviceKey;
      } catch { /* Only Arc Sleep decoration is skipped; the device read remains available. */ }
    }
    const igclSnapshotMatchesRequestedDevice = arcSleepSnapshot?.activeLimiter === 'igcl'
      && arcSleepSnapshot.limiterDeviceKey === selectedDeviceKey
      && arcSleepSnapshot.limiterDeviceKey === requestedDeviceKey;
    if (!useRtss || typeof rtssFrameLimiter?.getFrameLimit !== 'function') {
      const state = decorateGraphicsState(baseState, null);
      if (igclSnapshotMatchesRequestedDevice
        && arcSleepSnapshot.baseFrameLimit) {
        return {
          ...state,
          frameLimitSource: 'igcl',
          values: { ...(state.values ?? {}), frameLimit: { ...arcSleepSnapshot.baseFrameLimit } },
        };
      }
      return state;
    }
    const arcSleepBase = arcSleepSnapshot?.baseFrameLimit;
    let rtssState = null;
    try {
      const read = Promise.resolve().then(() => rtssFrameLimiter.getFrameLimit());
      if (rtssTimeoutMs > 0) {
        let timeout;
        try {
          rtssState = await Promise.race([
            read,
            new Promise((resolve) => { timeout = setTimeout(() => resolve(null), rtssTimeoutMs); }),
          ]);
        } finally {
          if (timeout !== undefined) clearTimeout(timeout);
        }
      } else {
        rtssState = await read;
      }
    } catch { /* IGCL fallback */ }
    if (rtssState?.ok === true && arcSleepBase && typeof arcSleepBase.enabled === 'boolean') {
      rtssState = {
        ...rtssState,
        limit: arcSleepBase.enabled === true ? arcSleepBase.value : 0,
        limiterEnabled: arcSleepBase.enabled === true,
      };
    }
    if (rtssState?.ok !== true && arcSleepSnapshot?.activeLimiter === 'rtss') {
      const safeBase = arcSleepBase
        && typeof arcSleepBase.enabled === 'boolean'
        && Number.isFinite(arcSleepBase.value)
        && arcSleepBase.value >= GRAPHICS_RTSS_FRAME_LIMIT_RANGE.min
        && arcSleepBase.value <= GRAPHICS_RTSS_FRAME_LIMIT_RANGE.max;
      if (safeBase) {
        return {
          ...baseState,
          supported: { ...(baseState?.supported ?? {}), frameLimit: true },
          frameLimitRange: { ...GRAPHICS_RTSS_FRAME_LIMIT_RANGE },
          frameLimitSource: 'rtss',
          frameLimitLiveChange: true,
          values: {
            ...(baseState?.values ?? {}),
            frameLimit: { enabled: arcSleepBase.enabled, value: arcSleepBase.value },
          },
        };
      }
      if (baseState?.supported?.frameLimit !== true) {
        throw new Error('FPS limiter status is temporarily unavailable; retry the check.');
      }
    }
    if (rtssState?.ok !== true
      && igclSnapshotMatchesRequestedDevice
      && arcSleepSnapshot.baseFrameLimit) {
      return {
        ...decorateGraphicsState(baseState, null),
        frameLimitSource: 'igcl',
        values: { ...(baseState.values ?? {}), frameLimit: { ...arcSleepSnapshot.baseFrameLimit } },
      };
    }
    return decorateGraphicsState(baseState, rtssState);
  };

  const readRtssGlobalGraphicsState = async (deviceId, { rtssTimeoutMs = 1200, requireDeviceState = false } = {}) => {
    let baseState = null;
    const gpuRead = (async () => {
      const resolvedDeviceId = await selectedGraphicsDeviceId(deviceId);
      return await backend.getGraphicsSettings(resolvedDeviceId);
    })().catch(() => null);

    let rtssState = null;
    if (typeof rtssFrameLimiter?.getFrameLimit === 'function') {
      try {
        const read = Promise.resolve().then(() => rtssFrameLimiter.getFrameLimit());
        if (rtssTimeoutMs > 0) {
          let timeout;
          try {
            rtssState = await Promise.race([
              read,
              new Promise((resolve) => { timeout = setTimeout(() => resolve(null), rtssTimeoutMs); }),
            ]);
          } finally {
            if (timeout !== undefined) clearTimeout(timeout);
          }
        } else {
          rtssState = await read;
        }
      } catch { /* The controller's saved Base Cap can still populate the state. */ }
    }
    let gpuReadTimeout;
    try {
      baseState = await Promise.race([
        gpuRead,
        new Promise((resolve) => { gpuReadTimeout = setTimeout(() => resolve(null), 250); }),
      ]);
    } finally {
      if (gpuReadTimeout !== undefined) clearTimeout(gpuReadTimeout);
    }
    // Graphics apply responses are broadcast to the full Graphics page,
    // which needs the complete device state to rebuild its other controls.
    if (requireDeviceState && !baseState) return null;
    const baseCap = arcSleepController?.getSnapshot?.().baseFrameLimit;
    if (baseCap && typeof baseCap.enabled === 'boolean'
      && Number.isFinite(baseCap.value)
      && baseCap.value >= GRAPHICS_RTSS_FRAME_LIMIT_RANGE.min
      && baseCap.value <= GRAPHICS_RTSS_FRAME_LIMIT_RANGE.max) {
      return decorateRtssFrameLimitState(baseState, baseCap);
    }
    if (rtssState?.ok === true) {
      const limit = Number.isFinite(rtssState.limit) ? Math.max(0, Math.round(rtssState.limit)) : 0;
      return decorateRtssFrameLimitState(baseState, {
        enabled: rtssState.limiterEnabled !== false && limit > 0,
        value: limit > 0 ? limit : GRAPHICS_RTSS_FRAME_LIMIT_RANGE.default,
      });
    }
    // A failed read does not establish that the limiter is disabled. Apply
    // results must retain their outcome even when read-back is unavailable.
    if (requireDeviceState) return null;
    throw new Error('FPS limiter status is temporarily unavailable; retry the check.');
  };

  const applyRtssFrameLimit = async (frameLimit, executablePath = null, removeProfile = false, rollbackToken = null) => {
    if (!frameLimit || typeof rtssFrameLimiter?.applyFrameLimit !== 'function') return null;
    try {
      const result = await rtssFrameLimiter.applyFrameLimit({
        enabled: frameLimit.enabled === true,
        value: frameLimit.value,
        executablePath,
        ...(removeProfile ? { removeProfile: true } : {}),
        ...(rollbackToken ? { rollbackToken } : {}),
      });
      if (result?.ok === true && result.used === true) {
        return {
          handled: true,
          result,
          perControl: { frameLimit: { ok: true, source: 'rtss' } },
        };
      }
      return { handled: false, result };
    } catch (cause) {
      return {
        handled: false,
        result: { ok: false, used: false, fallback: true, source: 'igcl', error: cause instanceof Error ? cause.message : String(cause) },
      };
    }
  };

  const rollbackRtssFrameLimit = async (rtssApply) => {
    if (rtssApply?.handled !== true) return { ok: true };
    const restoreToken = rtssApply.result?.restoreToken ?? null;
    if (restoreToken && typeof rtssFrameLimiter?.restoreFrameLimit === 'function') {
      try {
        const result = await rtssFrameLimiter.restoreFrameLimit(restoreToken);
        return result?.ok === true
          ? { ok: true }
          : { ok: false, error: result?.error ?? 'RTSS frame-limit rollback was not verified' };
      } catch (cause) {
        return { ok: false, error: cause instanceof Error ? cause.message : String(cause) };
      }
    }
    // Compatibility fallback for older injected controllers: use the
    // controller's existing ownership token and verify the resulting write.
    // New production controllers take the exact restoreToken path above so
    // denominator and shared-flag state are restored transactionally.
    const token = rtssApply.result?.rollbackToken ?? null;
    if (!token || typeof rtssFrameLimiter?.applyFrameLimit !== 'function') {
      return { ok: false, error: 'RTSS frame-limit rollback token is unavailable' };
    }
    const previousLimit = Number.isFinite(token.previousLimit) ? token.previousLimit : 0;
    try {
      const result = await applyRtssFrameLimit(
        { enabled: previousLimit > 0, value: previousLimit },
        null,
        false,
        token,
      );
      return result?.handled === true && result.result?.ok === true
        ? { ok: true }
        : { ok: false, error: result?.result?.error ?? 'RTSS frame-limit rollback was not verified' };
    } catch (cause) {
      return { ok: false, error: cause instanceof Error ? cause.message : String(cause) };
    }
  };

  const postprocessService = () => {
    if (!postprocessSharpening) throw new Error('Screen post-processing is unavailable in this session.');
    return postprocessSharpening;
  };
  const postprocessValue = (value) => {
    if (!value || typeof value !== 'object' || Array.isArray(value)
      || Object.keys(value).some((key) => !['enabled', 'percentage'].includes(key))
      || typeof value.enabled !== 'boolean' || !Number.isInteger(value.percentage)
      || value.percentage < 0 || value.percentage > 100) {
      throw new Error('Sharpening requires an enabled flag and a whole percentage from 0 to 100.');
    }
    return { enabled: value.enabled, percentage: value.percentage };
  };
  const asrPostprocessValue = (value) => {
    if (!value || typeof value !== 'object' || Array.isArray(value)
      || Object.keys(value).some((key) => key !== 'enabled')
      || typeof value.enabled !== 'boolean') {
      throw new Error('Arc Super Resolution requires an enabled flag.');
    }
    return { enabled: value.enabled };
  };
  // Layout mutations and their settings/overlay reactions form one broker
  // operation. A rejected operation must not block later requests.
  let layoutQueue = Promise.resolve();
  const withLayoutOperation = (operation) => {
    const result = layoutQueue.then(operation);
    layoutQueue = result.then(() => undefined, () => undefined);
    return result;
  };
  const withLayoutAndSettingsOperation = (operation) => queueSettingsSave(() => withLayoutOperation(operation));
  const mutateOverlayLayout = async (method, value) => {
    if (typeof overlayLayoutStore?.mutateAndApply !== 'function'
      && typeof overlayLayoutStore?.[method] !== 'function') throw new Error('Overlay layouts are unavailable');
    const combined = await overlayLayoutStore.mutateAndApply?.(method, value);
    let data;
    let alreadyPersisted = false;
    if (combined !== null && combined !== undefined) {
      if (!combined.data || !combined.cache || typeof store.acceptSettingsSnapshot !== 'function') {
        throw new Error('Native overlay layout transaction returned an invalid settings snapshot');
      }
      store.acceptSettingsSnapshot(combined.cache);
      data = combined.data;
      alreadyPersisted = true;
    } else {
      if (typeof overlayLayoutStore?.[method] !== 'function') throw new Error('Overlay layouts are unavailable');
      data = method === 'rename'
        ? await overlayLayoutStore.rename(value?.id, value?.name)
        : await overlayLayoutStore[method](value);
    }
    const selected = data.layouts?.find((item) => item.id === data.activeId) ?? data.layouts?.[0];
    if (method !== 'rename' && selected) await applyOverlayLayout(selected, { alreadyPersisted });
    return data;
  };
  const handlers = {
    'postprocess-sharpening:get': async (...args) => {
      assertNoPayload(args, 'postprocess-sharpening:get');
      return postprocessService().getGlobal();
    },
    'postprocess-sharpening:set': async (value, ...args) => {
      assertNoPayload(args, 'postprocess-sharpening:set');
      return postprocessService().setGlobal(postprocessValue(value));
    },
    'postprocess-sharpening:select-window': async (...args) => {
      assertNoPayload(args, 'postprocess-sharpening:select-window');
      return postprocessService().selectWindow();
    },
    'postprocess-sharpening:stop-window': async (...args) => {
      assertNoPayload(args, 'postprocess-sharpening:stop-window');
      return postprocessService().stopWindowSelection();
    },
    'postprocess-sharpening:hotkey-get': async (...args) => {
      assertNoPayload(args, 'postprocess-sharpening:hotkey-get');
      const settings = await store.loadSettings();
      return { accelerator: settings.postprocessScaleHotkey ?? 'Alt+F10', ...await getPostprocessScaleHotkeyState() };
    },
    'postprocess-sharpening:hotkey-set': async (value, ...args) => {
      assertNoPayload(args, 'postprocess-sharpening:hotkey-set');
      const accelerator = validatePostprocessScaleHotkey(value);
      const settings = await store.loadSettings();
      const hud = settings.overlayHotkeyLetter ?? 'O';
      const advanced = settings.advancedOverlayHotkeyLetter ?? 'P';
      if (overlayHotkeysCollide(accelerator, hud) || overlayHotkeysCollide(accelerator, advanced)) {
        throw new Error('Scale hotkey must differ from both overlay hotkeys.');
      }
      await store.saveSettings({ ...settings, postprocessScaleHotkey: accelerator });
      const registration = await onPostprocessScaleHotkeySettings({ postprocessScaleHotkey: accelerator });
      return { accelerator, ...(registration && typeof registration === 'object' ? registration : {}) };
    },
    'arc-super-resolution:get': async (...args) => {
      assertNoPayload(args, 'arc-super-resolution:get');
      return postprocessService().getAsr();
    },
    'arc-super-resolution:set': async (value, ...args) => {
      assertNoPayload(args, 'arc-super-resolution:set');
      return postprocessService().setAsr(asrPostprocessValue(value));
    },
    'health': async () => collectHealth(backend),

    'intel-driver-update-check': async (...args) => {
      assertNoPayload(args, 'intel-driver-update-check');
      return intelDriverUpdateService.check();
    },

    'intel-driver-library': async (kind, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-library takes one payload');
      if (kind !== 'arc' && kind !== 'pro') throw new Error('intel-driver-library: invalid kind');
      return intelDriverUpdateService.library(kind);
    },

    'intel-driver-release': async (kind, version, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-release takes two payloads');
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-release');
      return intelDriverUpdateService.resolveRelease(kind, version);
    },

    'intel-driver-download-page-open': async (kind, version, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-download-page-open takes one or two payloads');
      if (kind !== 'arc' && kind !== 'pro') throw new Error('intel-driver-download-page-open: invalid kind');
      if (version === undefined) return openExternal(INTEL_DRIVER_PAGES[kind].officialPageUrl);
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-download-page-open');
      const release = await intelDriverUpdateService.resolveRelease(kind, version);
      await openExternal(release.officialPageUrl);
    },

    'intel-driver-download-status': async (kind, version, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-download-status takes two payloads');
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-download-status');
      if (!intelDriverDownloadService) throw new Error('Intel driver downloads are unavailable');
      return intelDriverDownloadService.getStatus(kind, version);
    },

    'intel-driver-download-start': async (kind, version, licenseAccepted, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-download-start takes three payloads');
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-download-start');
      if (licenseAccepted !== true) throw new Error('Intel license agreement must be explicitly accepted');
      if (!intelDriverDownloadService) throw new Error('Intel driver downloads are unavailable');
      return intelDriverDownloadService.startDownload(kind, version, (progress) => {
        emit('intel-driver-download:progress', progress);
      });
    },

    'intel-driver-download-cancel': async (kind, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-download-cancel takes one payload');
      if (kind !== 'arc' && kind !== 'pro') throw new Error('intel-driver-download-cancel: invalid kind');
      if (!intelDriverDownloadService) throw new Error('Intel driver downloads are unavailable');
      return intelDriverDownloadService.cancelDownload(kind);
    },

    'intel-driver-download-delete': async (kind, version, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-download-delete takes two payloads');
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-download-delete');
      if (!intelDriverDownloadService) throw new Error('Intel driver downloads are unavailable');
      return intelDriverDownloadService.deleteDownloaded(kind, version);
    },

    'intel-driver-install': async (kind, version, ...args) => {
      if (args.length !== 0) throw new Error('intel-driver-install takes two payloads');
      validateIntelDriverDownloadIdentity(kind, version, 'intel-driver-install');
      if (!intelDriverDownloadService) throw new Error('Intel driver downloads are unavailable');
      return intelDriverDownloadService.installDownloaded(kind, version);
    },

      'list-devices': async () => {
        try {
          return await backend.listDevices();
        } catch (err) {
          // 1.0.1 no-Intel round: a backend INIT failure (the IGCL runtime
          // DLL not found / ctlInit / enumeration failed - health then
          // reports igclLoaded false) degrades to an EMPTY list instead of
          // throwing: the renderer distinguishes "no Intel GPU" (health
          // igclLoaded false + devices empty) and continues booting in the
          // no-device mode. The catch keeps the throw for any NON-init IPC
          // failure (the smoke/apply flows keep their own init handling).
          if (typeof backend.initError !== 'undefined' && backend.initError !== null) {
            return [];
          }
          throw err;
        }
      },

      // M4-F: the persisted GPU selection. device-get is the boot read (the
      // persisted id may be null - absent field -> the devices[0] fallback
      // resolves at boot); device-set is the ONLY writer (like oc-mode-set -
      // profiles-settings-save carries it read-modify-write but never
      // chooses it). The id is validated as a non-negative integer; the
      // enumerated-set check is the boot resolution's job (self-heal).
      // M29: device-get/set carry both the session id and durable hardware key.
      'device-get': async (...args) => {
        assertNoPayload(args, 'device-get');
        const s = await store.loadSettings();
        return { deviceId: s.deviceId, deviceKey: s.deviceKey ?? null };
      },
      // M151: the persisted selection remains a user-owned setting. This
      // separate read-only channel supplies the automatic startup preference
      // so a stale/legacy iGPU selection can never force the focused view away
      // from a live discrete adapter. It is intentionally not persisted.
      'device-preferred-get': async (...args) => {
        assertNoPayload(args, 'device-preferred-get');
        try {
          return await preferredSelection();
        } catch {
          return { deviceId: null, deviceKey: null };
        }
      },
      // Main-renderer selection generations survive renderer reloads in this
      // process. The renderer handshakes before its first selection push so
      // its local counter cannot restart below the main-owned latest value.
      'device-selection-generation-get': async (...args) => {
        assertNoPayload(args, 'device-selection-generation-get');
        return { generation: latestMainSelectionGeneration };
      },

      'device-set': async (selection) => {
        const isObject = typeof selection === 'object' && selection !== null;
        const deviceId = isObject ? selection.deviceId : selection;
        assertValidDeviceId(deviceId);
        const cur = await store.loadSettings();
        const devices = await backend.listDevices();
        const device = devices.find((d) => d.id === deviceId);
        if (!device) throw new Error(`unknown device id ${deviceId}`);
        if (device.identityAmbiguous === true) {
          throw new Error(`cannot persist selection for device id ${deviceId}: physical identity is ambiguous`);
        }
        const deviceKey = device.deviceKey ?? deviceHardwareKey(device);
        if (isObject && selection.deviceKey !== undefined
          && (typeof selection.deviceKey !== 'string' || selection.deviceKey !== deviceKey)) {
          throw new Error(`device key mismatch for device id ${deviceId}`);
        }
        await store.saveSettings({ ...cur, deviceId, deviceKey });
        try {
          await requestRtssOverlaySync({ ...cur, deviceId, deviceKey });
        } catch (err) {
          console.log(`[rtss-overlay] device selection sync failed: ${err.message}`);
        }
        return { deviceId, deviceKey };
      },
      // M31: panel selection requests are explicit and durable-key based.
      // This channel only wakes the main renderer; it never owns telemetry,
      // persistence, or a second device-set flow.
      'device-selection-request': async (deviceKey) => {
        if (typeof deviceKey !== 'string' || deviceKey.length === 0) {
          throw new Error('deviceKey must be a non-empty string');
        }
        emit('device-selection:request', { deviceKey });
        return { accepted: true };
      },

      'device-selection-push': async (payload) => {
        if (!payload || typeof payload !== 'object') throw new Error('selection payload must be an object');
        assertValidDeviceId(payload.deviceId);
        if (payload.deviceKey !== null && typeof payload.deviceKey !== 'string') {
          throw new Error('selection deviceKey must be a string or null');
        }
        if (payload.selectionGeneration !== undefined
          && (!Number.isInteger(payload.selectionGeneration) || payload.selectionGeneration < 0)) {
          throw new Error('selectionGeneration must be a non-negative integer');
        }
        if (!payload.caps || typeof payload.caps !== 'object' || !payload.state || typeof payload.state !== 'object') {
          throw new Error('selection payload must carry caps and state');
        }
        const generation = payload.selectionGeneration;
        if (generation !== undefined) {
          if (generation <= latestMainSelectionGeneration) {
            throw new Error('stale device selection payload');
          }
          // Reserve the generation before the async store read so concurrent
          // pushes cannot both pass the initial comparison.
          latestMainSelectionGeneration = generation;
        }
        // The main renderer saves the durable selection before publishing its
        // atomic pair. A late response from an older switch must not fan out
        // after a newer persisted selection has won. Sequenced main-renderer
        // pushes remain valid when deviceSet could not persist the session
        // switch; the monotonic generation is the in-memory source of truth.
        const persisted = await store.loadSettings();
        if (generation !== undefined && generation !== latestMainSelectionGeneration) {
          throw new Error('stale device selection payload');
        }
        if (generation === undefined && persisted.deviceId !== null
          && (persisted.deviceId !== payload.deviceId
            || (persisted.deviceKey ?? null) !== (payload.deviceKey ?? null))) {
          throw new Error('stale device selection payload');
        }
        emit('device-selection:updated', {
          deviceId: payload.deviceId,
          deviceKey: payload.deviceKey ?? null,
          caps: payload.caps,
          state: payload.state,
        });
        return { accepted: true };
      },

      'get-capabilities': async (deviceId) => {
        assertValidDeviceId(deviceId);
        return backend.getCapabilities(deviceId);
      },

      'get-current-settings': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const state = await backend.getCurrentSettings(deviceId);
        // On affected Alchemist packages the V1 temperature getter returns a
        // stock 90 C/zero sentinel after accepting an extended write. Surface
        // the adapter's identity-scoped accepted setpoint so the UI does not
        // regress to 90 C or claim the readback was unavailable.
        const target = await backend.getDeviceTarget?.(deviceId);
        const physicalTarget = physicalTargetOf(target);
        const accepted = acceptedTemperatureLimits.get(acceptedTemperatureKey(
          deviceId,
          target?.deviceKey ?? null,
          physicalTarget,
        ))
          ?? oldIgcl?.getAcceptedTemperatureLimitC?.(deviceId, target?.deviceKey ?? null, physicalTarget);
        if (state && Number.isFinite(accepted)
          && (state.tempLimitC === null
            || state.tempLimitCReadBackUnavailable === true
            || (Number.isFinite(state.tempLimitC) && accepted > state.tempLimitC))) {
          return {
            ...state,
            tempLimitC: accepted,
            tempLimitCReadBackUnavailable: false,
            tempLimitCReadBackSource: 'accepted-write',
          };
        }
        return state;
      },

      // M17f: the sysman PL2 read-out source - { sustainedW, burstW, peakW }
      // when the sysman layer answers, null when it is absent (the honest
      // '-' on the power-limit card). Never throws (the consumer is
      // defensive; the renderer degrades to the '-' line on null/error).
      // M17f (step-4 N2): DEVICE-SCOPED - the deviceId threads into the
      // read (the domain is per-device; the mock keys on it - the
      // multi-device read-out mismatch fix).
      'power-limits:read': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const target = await backend.getDeviceTarget?.(deviceId);
        if (target?.synthetic || target?.backendKind === 'os') return null;
        if (!sysmanPowerLimits) return null;
        try {
          // M163: Sysman is a separate process/context, so carry the same
          // physical proof used by elevated applies. A session id alone is
          // not enough when the helper enumerates multiple adapters.
          return await sysmanPowerLimits.readLimits(deviceId, physicalTargetOf(target));
        } catch {
          return null;
        }
      },

      // The negative Alchemist voltage offset is a separate Sysman read-back
      // surface because the IGCL-backed getCurrentSettings() value may be
      // unavailable while the offset is active. Keep explicit helper errors
      // so the renderer can distinguish a real zero from unavailable data.
      // M163: carry the same physical adapter proof used by the write path.
      'voltage-offset:read': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const target = await backend.getDeviceTarget?.(deviceId);
        if (target?.synthetic || target?.backendKind === 'os') return null;
        if (!sysmanPowerLimits) return null;
        try {
          if (typeof sysmanPowerLimits.readVoltageOffsetResult === 'function') {
            return await sysmanPowerLimits.readVoltageOffsetResult(deviceId, physicalTargetOf(target));
          }
          if (typeof sysmanPowerLimits.readVoltageOffset === 'function') {
            const result = await sysmanPowerLimits.readVoltageOffset(deviceId, physicalTargetOf(target));
            if (result?.ok === false) return result;
            if (result && Number.isFinite(result.targetV) && Number.isFinite(result.offsetV)) {
              return { ok: true, ...result };
            }
            return { ok: false, errorCode: 'unavailable', message: 'the sysman voltage offset read returned no result' };
          }
          return { ok: false, errorCode: 'unsupported', message: 'the Sysman voltage offset read is unavailable' };
        } catch (err) {
          return { ok: false, errorCode: 'unavailable', message: err instanceof Error ? err.message : String(err) };
        }
      },

      // M8 (the Graphics tab): the 3D-feature surface. 'graphics:get' is the
      // page's load read (assertValidDeviceId-guarded - the renderer NEVER
      // calls it with a null deviceId: the no-Intel page guard renders
      // 'No GPU available.' first, plan-review S3). The backend never
      // throws - the all-false/null state is the honest degrade.
      'graphics:get': async (deviceId, expectedDeviceKey) => {
        assertValidDeviceId(deviceId);
        const expectedKey = await graphicsExpectedDeviceKey(deviceId, expectedDeviceKey);
        const resolvedDeviceId = (await resolveSelectedGraphicsDevice(deviceId, expectedKey)).id;
        const read = async () => readGraphicsState(resolvedDeviceId);
        return arcSleepController?.withTransaction
          ? arcSleepController.withTransaction(read)
          : read();
      },

      // Arc Sleep's Base FPS Cap panel needs a fast, independent read so it
      // can recover even when the controller's serialized RTSS queue stalls.
      'arc-sleep-base-cap-get': async (deviceId, expectedDeviceKey) => {
        assertValidDeviceId(deviceId);
        if (arcSleepController?.getSnapshot?.().activeLimiter === 'rtss') {
          return readRtssGlobalGraphicsState(deviceId, { rtssTimeoutMs: 1200 });
        }
        const expectedKey = await graphicsExpectedDeviceKey(deviceId, expectedDeviceKey);
        const resolvedDeviceId = (await resolveSelectedGraphicsDevice(deviceId, expectedKey)).id;
        return readGraphicsState(resolvedDeviceId, { rtssTimeoutMs: 1200 });
      },

      'arc-sleep-state-get': async (...args) => {
        assertNoPayload(args, 'arc-sleep-state-get');
        if (typeof arcSleepController?.getSnapshot !== 'function') {
          return {
            rtssAvailable: false,
            activeLimiter: null,
            limiterDeviceName: null,
            limiterDeviceKey: null,
            liveAdjustmentSupported: false,
            frameLimitEffectiveNow: false,
            baseCapFps: null,
            baseFrameLimit: null,
            effectiveCapFps: null,
            policy: null,
            status: 'limiter-unavailable',
            message: 'Arc Sleep is unavailable in this runtime.',
            diagnostics: { gpuUtilPct: null, reportedFps: null, fpsStatus: 'gpu-unavailable', fastAdjustmentApplied: false },
          };
        }
        // This is a read of in-memory controller state. Keep it outside the
        // RTSS transaction queue so the UI can report progress if RTSS stalls.
        return arcSleepController.getSnapshot();
      },

      // M8: the DEDICATED graphics apply path (plan-review S1 - the OC
      // machinery cannot carry a graphics payload: sanitizeSettings throws
      // on unknown controls, the worker op whitelist was OC-only, the
      // waiver semantics do not transfer). No ocModeRefusal, no
      // extendedUnavailableRefusal, no OC waiver retry - 3D features have
      // no OC waiver. The elevation-aware runner mirrors apply(): the
      // in-process branch + the elevated 'graphics-apply' worker branch
      // (the elevation toast pattern stays on the page). The response
      // envelope is { ok, perControl, graphicsState } with the FRESH
      // getGraphicsSettings read-back for the page's per-control refresh.
      'graphics:apply': async (deviceId, payload, expectedDeviceKey) => {
        const apply = async (arcSleepTransaction = null) => {
        assertValidDeviceId(deviceId);
        // Base Cap is a global RTSS setting. Keep this narrow path clear of
        // selected-GPU identity resolution and every driver apply route.
        if (typeof payload === 'object' && payload !== null && !Array.isArray(payload)
          && Object.keys(payload).length === 1 && Object.prototype.hasOwnProperty.call(payload, 'frameLimit')
          && arcSleepTransaction?.requiredSource === 'rtss'
          && typeof arcSleepTransaction?.setBaseFrameLimit === 'function') {
          const settings = sanitizeGraphicsSettings(payload, GRAPHICS_RTSS_FRAME_LIMIT_RANGE);
          const rtssApply = await arcSleepTransaction.setBaseFrameLimit(settings.frameLimit, { requiredSource: 'rtss' });
          const ok = rtssApply?.handled === true && rtssApply?.ok === true;
          let rollback = { ok: true };
          if (!ok && typeof rtssApply?.rollback === 'function') {
            try { rollback = await rtssApply.rollback(); }
            catch (error) { rollback = { ok: false, error: error instanceof Error ? error.message : String(error) }; }
          }
          const graphicsState = await readRtssGlobalGraphicsState(deviceId, { requireDeviceState: true });
          return {
            ok: ok && rollback.ok === true,
            perControl: { frameLimit: ok && rollback.ok === true
              ? { ok: true, source: 'rtss' }
              : { ok: false,
                errorCode: !rollback.ok ? 'cleanup-pending' : (rtssApply?.errorCode ?? 'limiter-unavailable'),
                message: !rollback.ok
                  ? `RTSS rollback failed: ${rollback.error ?? 'the previous FPS limit could not be restored'}`
                  : (rtssApply?.error ?? 'RTSS could not safely apply the global FPS limit.') },
            },
            graphicsState,
          };
        }
        expectedDeviceKey = await graphicsExpectedDeviceKey(deviceId, expectedDeviceKey);
        const resolved = await resolveSelectedGraphicsDevice(deviceId, expectedDeviceKey);
        const resolvedDeviceId = resolved.id;
        const target = resolved.target;
        const targetMatchesKey = target?.deviceKey === expectedDeviceKey
          || (Array.isArray(target?.deviceKeys) && target.deviceKeys.includes(expectedDeviceKey));
        if (expectedDeviceKey && (!target || target.identityAmbiguous === true || !targetMatchesKey)) {
          throw new Error(`stale GPU target: device id ${resolvedDeviceId} no longer resolves to ${expectedDeviceKey}`);
        }
        const baseGraphicsState = await backend.getGraphicsSettings(resolvedDeviceId);
        let rtssFrameState = null;
        if (typeof rtssFrameLimiter?.getFrameLimit === 'function') {
          try { rtssFrameState = await rtssFrameLimiter.getFrameLimit(); } catch { /* IGCL fallback */ }
        }
        // The FPS clamp range: the device's FRESH graphics state (the
        // driver-reported range; the 30-300-1-60 fallback inside the
        // validator when the read degrades).
        const range = rtssFrameState?.ok === true
          ? GRAPHICS_RTSS_FRAME_LIMIT_RANGE
          : baseGraphicsState?.frameLimitRange ?? null;
        const settings = sanitizeGraphicsSettings(payload, range);
        if (target?.synthetic || target?.backendKind === 'os') {
          const perControl = Object.fromEntries(Object.keys(settings).map((key) => [key, { ok: false, errorCode: 'unsupported', message: 'graphics features are not supported on this GPU' }]));
          return { ok: Object.keys(perControl).length === 0, perControl, graphicsState: decorateGraphicsState(baseGraphicsState, null) };
        }
        let settingsForDriver = { ...settings };
        const frameLimitRequested = Object.prototype.hasOwnProperty.call(settings, 'frameLimit');
        const controllerOwnsFrameLimit = typeof arcSleepTransaction?.setBaseFrameLimit === 'function';
        // A native-owner host hands the broker a read-only handle (`getSnapshot`,
        // no `withTransaction`), so this apply runs without a transaction at all.
        // Reaching `graphics:apply` in that state means the native Graphics gate
        // delegated - it only does that for a journal it cannot parse, i.e. a cap
        // that may belong to another writer - or that the host has no controller.
        // Either way a direct RTSS/driver frame-limit write would land with no
        // recovery record and could clobber a cap Arc Sleep does not own, so the
        // request fails closed instead.
        const arcSleepSeamWithheld = typeof arcSleepController?.getSnapshot === 'function'
          && typeof arcSleepController?.withTransaction !== 'function';
        const frameLimitRefused = frameLimitRequested
          && (arcSleepSeamWithheld || (arcSleepTransaction != null && !controllerOwnsFrameLimit));
        const frameLimitOwned = controllerOwnsFrameLimit || frameLimitRefused;
        const rtssApply = frameLimitRefused
          ? {
            handled: false,
            ok: false,
            error: 'Arc Sleep owns the FPS limiter on this host and could not verify that changing it is safe.',
          }
          : (frameLimitRequested
            ? (controllerOwnsFrameLimit
              ? await arcSleepTransaction.setBaseFrameLimit(settings.frameLimit, { deviceKey: target?.deviceKey ?? expectedDeviceKey })
              : await applyRtssFrameLimit(settings.frameLimit))
            : null);
        if (rtssApply?.handled === false && !frameLimitOwned && frameLimitRequested) {
          // RTSS may expose a wider 1-1000 range than the Intel driver. If a
          // verified RTSS write fails, re-clamp this same request against the
          // driver range before taking the IGCL fallback path.
          settingsForDriver.frameLimit = sanitizeGraphicsSettings(
            { frameLimit: settings.frameLimit },
            baseGraphicsState?.frameLimitRange ?? null,
          ).frameLimit;
        }
        if (rtssApply?.handled === true) {
          const { frameLimit: _rtssFrameLimit, ...withoutFrameLimit } = settingsForDriver;
          settingsForDriver = withoutFrameLimit;
        } else if (frameLimitOwned && frameLimitRequested) {
          // The Arc Sleep controller owns provider selection, identity pinning,
          // recovery journaling and read-back. Never bypass it with a direct
          // driver write when both its RTSS and IGCL paths refuse a request.
          const { frameLimit: _ownedFrameLimit, ...withoutFrameLimit } = settingsForDriver;
          settingsForDriver = withoutFrameLimit;
        }
        let driverOut = { ok: true, perControl: {} };
        let driverError = null;
        if (Object.keys(settingsForDriver).length > 0) {
          try {
            if (typeof applyRunner?.graphicsApplyIsolated === 'function') {
              driverOut = await applyRunner.graphicsApplyIsolated({ deviceId: resolvedDeviceId, deviceKey: target?.deviceKey ?? null, physicalTarget: physicalTargetOf(target), settings: settingsForDriver });
            } else if (applyRunner?.needsWorker?.()) {
              driverOut = await applyRunner.graphicsApply({ deviceId: resolvedDeviceId, deviceKey: target?.deviceKey ?? null, physicalTarget: physicalTargetOf(target), settings: settingsForDriver });
            } else {
              driverOut = await backend.setGraphicsSettings(resolvedDeviceId, settingsForDriver);
            }
          } catch (cause) {
            driverError = cause;
            driverOut = { ok: false, perControl: {} };
          }
        }
        const frameLimitOwnerFailed = frameLimitOwned
          && frameLimitRequested
          && rtssApply?.handled !== true;
        const rtssRollback = driverOut?.ok === true && !frameLimitOwnerFailed
          ? { ok: true }
          : (typeof rtssApply?.rollback === 'function'
            ? await rtssApply.rollback()
            : await rollbackRtssFrameLimit(rtssApply));
        let graphicsState = null;
        try { graphicsState = await readGraphicsState(resolvedDeviceId, { useRtss: rtssApply?.handled !== false }); } catch { /* degraded */ }
        const perControl = { ...(driverOut?.perControl ?? {}) };
        if (rtssApply?.handled === true) {
          if (rtssRollback.ok === true && driverOut?.ok === true) {
            Object.assign(perControl, rtssApply.perControl);
          } else if (rtssRollback.ok === true) {
            perControl.frameLimit = {
              ok: false,
              errorCode: 'rolled-back',
              message: 'The FPS limit was rolled back because another graphics setting failed',
            };
          } else {
            perControl.frameLimit = {
              ok: false,
              errorCode: 'cleanup-pending',
              message: `FPS limit rollback failed: ${rtssRollback.error}`,
            };
          }
        } else if (frameLimitOwned && frameLimitRequested) {
          perControl.frameLimit = {
            ok: false,
            errorCode: 'limiter-unavailable',
            message: rtssApply?.error ?? 'Arc Sleep could not safely apply the FPS limiter.',
          };
        }
        if (driverError) {
          const rollbackMessage = rtssRollback.ok === true
            ? 'The FPS limit change was rolled back.'
            : `FPS limit cleanup is still pending: ${rtssRollback.error}`;
          throw new Error(`${driverError instanceof Error ? driverError.message : String(driverError)}. ${rollbackMessage}`);
        }
        const controlsOk = Object.values(perControl).every((result) => result?.ok !== false);
        return { ok: driverOut?.ok === true && rtssRollback.ok === true && controlsOk, perControl, graphicsState };
        };
        const rtssOnlyBaseCap = typeof payload === 'object' && payload !== null && !Array.isArray(payload)
          && Object.keys(payload).length === 1 && Object.prototype.hasOwnProperty.call(payload, 'frameLimit')
          && arcSleepController?.getSnapshot?.().activeLimiter === 'rtss';
        return arcSleepController?.withTransaction
          ? arcSleepController.withTransaction(apply, { requiredSource: rtssOnlyBaseCap ? 'rtss' : null })
          : apply();
      },

      // M10b (the Graphics "Display" view): the display-output surface.
      // 'display:get' is the page's Display-view load read
      // (assertValidDeviceId-guarded like graphics:get - the renderer NEVER
      // calls it with a null deviceId: the no-Intel page guard renders
      // 'No GPU available.' first). Ordinary read failures degrade to
      // { displays: [] }; keyed stale-target failures are surfaced so the
      // renderer cannot display another adapter's state after reordering.
      'display:get': async (deviceId, expectedDeviceKey) => {
        assertValidDeviceId(deviceId);
        // Mock/legacy clients keep the original unkeyed read contract. A
        // real keyed request pins the numeric session id to the physical
        // adapter the renderer selected; the backend rechecks this identity
        // against a fresh IGCL device resolution under the Display lock.
        if (backend.kind === 'mock' || expectedDeviceKey === undefined) {
          return backend.getDisplaySettings(deviceId);
        }
        if (typeof expectedDeviceKey !== 'string' || expectedDeviceKey.trim().length === 0) {
          throw new Error('invalid GPU target: expected device key must be a nonempty string');
        }
        return backend.getDisplaySettings(deviceId, expectedDeviceKey);
      },

      // M10b: the DEDICATED display apply path (plan-review S1, the
      // graphics-apply twin - the OC machinery cannot carry a display
      // payload: display settings have no OC waiver and no OC-mode gate).
      // No ocModeRefusal, no extendedUnavailableRefusal, no OC waiver
      // retry. The elevation-aware runner mirrors graphics:apply: the
      // in-process branch + the elevated 'display-apply' worker branch (the
      // elevation toast pattern stays on the page). The response envelope
      // is { ok, perControl, displayState } with the FRESH
      // getDisplaySettings read-back for the page's per-control refresh.
      'display:apply': async (deviceId, request) => {
        assertValidDeviceId(deviceId);
        if (typeof request !== 'object' || request === null || Array.isArray(request)) {
          throw new Error('display apply request must be a plain object');
        }
        if (typeof request.deviceKey !== 'string' || request.deviceKey.length === 0
          || typeof request.displayKey !== 'string' || request.displayKey.length === 0) {
          throw new Error('display apply request requires stable deviceKey and displayKey');
        }
        const displayNamespaceEnd = request.displayKey.indexOf('|display|');
        if (displayKeySuffix(request.displayKey) === null
          || displayNamespaceEnd < 1
          || request.displayKey.slice(0, displayNamespaceEnd) !== request.deviceKey) {
          throw new Error('display apply request displayKey does not match the selected graphics adapter');
        }
        const initialTarget = await backend.getDeviceTarget?.(deviceId);
        if (!initialTarget) {
          throw new Error('stale display target: the selected graphics adapter changed; refresh Display and try again');
        }
        const physicalTarget = physicalTargetOf(initialTarget);
        // Let the unified backend revalidate the selected key against the
        // current physical target. It accepts only a uniquely retained alias
        // and rejects ambiguity, replug, and physical identity changes.
        const target = await backend.getDeviceTarget?.(deviceId, request.deviceKey, physicalTarget) ?? initialTarget;
        const aliases = await backend.listDevices?.();
        if (target.synthetic || target.backendKind === 'os' || target.identityAmbiguous === true
          || (request.deviceKey !== target.deviceKey
            && (!Array.isArray(aliases)
              || aliases.filter((row) => row.deviceKey === request.deviceKey || row.deviceKeys?.includes(request.deviceKey)).length !== 1
              || !target.deviceKeys?.includes(request.deviceKey)))) {
          throw new Error('stale display target: the selected graphics adapter changed; refresh Display and try again');
        }
        const lockKey = `${target.deviceKey}|${displayKeyInNamespace(request.displayKey, target.deviceKey)}`;
        return withDisplayApplyLock(lockKey, async () => {
          const currentTarget = await backend.getDeviceTarget?.(deviceId, request.deviceKey, physicalTarget);
          const currentAliases = await backend.listDevices?.();
          if (!currentTarget || currentTarget.deviceKey !== target.deviceKey
            || currentTarget.identityAmbiguous === true || currentTarget.synthetic || currentTarget.backendKind === 'os'
            || (request.deviceKey !== currentTarget.deviceKey
              && (!Array.isArray(currentAliases)
                || currentAliases.filter((row) => row.deviceKey === request.deviceKey || row.deviceKeys?.includes(request.deviceKey)).length !== 1
                || !currentTarget.deviceKeys?.includes(request.deviceKey)))) {
            throw new Error('stale display target: the selected graphics adapter changed; refresh Display and try again');
          }
          const displayKey = displayKeyInNamespace(request.displayKey, currentTarget.deviceKey);
          const settings = sanitizeDisplaySettings(request.patch);
          const applyRequest = { deviceId, deviceKey: currentTarget.deviceKey, displayKey, physicalTarget: physicalTargetOf(currentTarget), settings };
          if (applyRunner) {
            const out = await applyRunner.displayApply(applyRequest);
            return { ok: out.ok === true, perControl: out.perControl ?? {}, displayState: out.displayState ?? null };
          }
          await backend.assertDeviceTarget?.(deviceId, currentTarget.deviceKey, physicalTargetOf(currentTarget));
          const out = await backend.setDisplaySettings(deviceId, { deviceKey: currentTarget.deviceKey, displayKey, patch: settings });
          let displayState = null;
          try { displayState = await backend.getDisplaySettings(deviceId); } catch { /* degraded */ }
          return { ok: out.ok, perControl: out.perControl, displayState };
        });
      },

      'apply-settings': async (deviceId, payload, opts) => withBrokerApplyTransaction(async () => {
        assertValidDeviceId(deviceId);
        const settings = sanitizeSettings(payload);
        let expectedTarget = null;
        if (opts?.expectedTarget !== undefined) {
          const value = opts.expectedTarget;
          if (!value || typeof value !== 'object' || Array.isArray(value)
            || typeof value.deviceKey !== 'string' || !value.deviceKey.trim()
            || !value.physicalTarget || typeof value.physicalTarget !== 'object' || Array.isArray(value.physicalTarget)
            || typeof backend.assertDeviceTarget !== 'function' || typeof backend.getDeviceTarget !== 'function') {
            throw new Error('apply-settings: expected target requires a stable GPU key and physical proof');
          }
          expectedTarget = { deviceKey: value.deviceKey, physicalTarget: structuredClone(value.physicalTarget) };
          await backend.assertDeviceTarget(deviceId, expectedTarget.deviceKey, expectedTarget.physicalTarget);
        }
        if (opts?.resumeRestore === true
          && (!expectedTarget || Object.keys(settings).some((key) => !['fanMode', 'fanCurve', 'fixedFanPct'].includes(key)))) {
          throw new Error('apply-settings: resume restore requires a physically verified fan-only request');
        }
        // M3-C-E: the OC-mode gate runs BEFORE every clamp - an explicit
        // pre-clamp REFUSAL, never a clamp. Stock mode refuses anything
        // beyond the standard limits (252 W / 90 C) with the mode message;
        // advanced mode refuses only above the sysman-primary ceiling
        // (375 W on the A770 / 115 C - never clamps, so an above-ceiling
        // request is reported honestly).
        // A config-refusal is NOT a hardware failure: it must never trigger
        // the reset-to-defaults fallback anywhere downstream.
        // M4-E: the gate is unit-aware - it receives the capability RANGES
        // so percent-unit devices (Battlemage) are never mode-refused (the
        // units probe is a device property, identical on both sides of the
        // worker boundary - never the extendedRanges flag). The caps read
        // is a capability probe, not a write; the gate still refuses before
        // any clamp.
        // M4O: a profileApply (the Profiles-page Apply button) SKIPS the
        // STOCK gate - the mode is the interactive slider gate ONLY, a
        // saved profile applies as saved (uniform with the boot/tray/
        // --apply-profile paths). The CEILING refusal STAYS: a hand-edited
        // above-ceiling profile (above the M21 sysman-primary 375 W on the
        // A770) must refuse with OC_CEILING_REFUSAL_MSG, never a
        // silent clamp. The flagless interactive path is UNCHANGED - the
        // mode still gates the slider applies.
        if (Number.isFinite(settings.tempLimitC) && temperatureRefusalCacheFailure(backend)) {
          let state = null;
          try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
          const perControl = Object.fromEntries(Object.keys(settings).map((key) => [key, {
            ok: false,
            errorCode: 'refusal-cache-unavailable',
            message: TEMPERATURE_REFUSAL_CACHE_UNAVAILABLE_MESSAGE,
          }]));
          return {
            result: { ok: false, perControl },
            state,
            temperatureRefusalCacheUnavailable: true,
          };
        }
        const caps = await backend.getCapabilities(deviceId);
        const persisted = await store.loadSettings();
        // Capabilities are the authoritative mode for this physical GPU.
        // The persisted scalar/map fallback is only for older backends that
        // do not yet echo ocMode in their capability payload.
        const target = await modeTarget(deviceId);
        const { mode: keyedMode, conflict, identityStale } = await persistedDeviceMode(target, persisted);
        const modeIdentityConflict = conflict || identityStale;
        // A keyed persisted mode wins for a physical adapter. With no keyed
        // override, retain the legacy scalar setting as the session default;
        // the capability echo is only a fallback for older callers that do
        // not persist settings. This keeps direct IPC tests and old settings
        // files compatible while preventing one GPU's keyed mode from
        // leaking into another GPU's apply gate.
        const ocMode = modeIdentityConflict
          ? 'stock'
          : keyedMode === 'advanced' || keyedMode === 'stock'
          ? keyedMode
          : persisted.ocMode === 'advanced' || persisted.ocMode === 'stock'
            ? persisted.ocMode
            : caps?.ocMode;
        if (caps?.overclockingSupported === false) {
          const perControl = Object.fromEntries(Object.keys(settings).map((key) => [key, { ok: false, errorCode: 'unsupported', message: 'overclocking is not supported on this GPU' }]));
          return { result: { ok: Object.keys(perControl).length === 0, perControl }, state: await backend.getCurrentSettings(deviceId) };
        }
        // M17c: the device-scoped gate thresholds - the caps carry the
        // device identity (pciDeviceId/aibVendor/aibModel), which the
        // ocModeRefusal limits-key resolves from the pure device-limits
        // table (the listed rows' ceilings for listed cards, the default
        // row for unlisted - never caps.ranges).
        // M17d (Run D): the GATE MODE is the mode the whole apply runs
        // under - the same value ocModeRefusal receives and the same value
        // threaded into splitByRuntime (via runApply -> executeApply -> the
        // V1-call pin): the persisted ocMode for interactive applies,
        // OC_MODE_ADVANCED for profile applies (a saved profile applies as
        // saved - the advanced-gated split routes its W/C values through
        // the V1 runtime, per the 2026-08-12 A750 probe verdict).
        const gateMode = opts?.profileApply === true ? OC_MODE_ADVANCED : ocMode;
        const refusal = ocModeRefusal(gateMode, settings, caps.ranges, caps);
        if (refusal) {
          // M3-C review F2: the refusal envelope carries the FRESH device
          // state (getCurrentSettings is cheap - the refusal never touched
          // the GPU). A null state would be stored by the renderer
          // unconditionally and null out its device state (the OC page
          // renders 'Loading device capabilities…' forever and the dirty
          // helpers throw on it). Degraded to null only if the read itself
          // fails - the renderer's non-null guard covers that too.
          let state = null;
          try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
          return { result: { ok: false, perControl: refusalPerControl(refusal) }, state, ocModeRefused: true };
        }
        // M3-C step-5 F1: advanced mode + a NOT-capable bundled 2023 runtime
        // (the future-driver degradation EXTENDED_UNAVAILABLE_MSG exists
        // for) must refuse extended values BEFORE any clamp - clamping
        // 300 W to 252 W and reporting ok:true would be a false success
        // claim. Keyed on caps.extendedRanges (the capability probe is
        // identical on both sides of the worker boundary), never on the
        // mode. Same refusal envelope as the mode gate: fresh state, never
        // a defaults-restore downstream.
        // M4O: a profileApply keys the probe on the RUNTIME capability
        // (oldIgcl.isCapable) instead of the mode-gated caps flag - the
        // ipc-core ctx has oldIgcl; a genuinely not-capable driver (the
        // default createNullOldIgcl) still refuses honestly.
        // M46/F1: when the product is unelevated, the elevated worker owns
        // the bundled 2023-runtime capability decision. The parent can
        // legitimately report Advanced W/C ranges from its installed/runtime
        // surface while its own ctlInit probe fails with ERROR_KMD_CALL; do
        // not reject or clamp the request before it reaches that worker.
        // An in-process path still keys the refusal on its actual OldIgcl
        // capability, preserving the honest no-runtime failure.
        const delegatedAdvancedRuntime = gateMode === OC_MODE_ADVANCED
          && applyRunner?.needsWorker?.() === true;
        let unavailableCaps = caps;
        if (delegatedAdvancedRuntime) {
          unavailableCaps = {
            ...caps,
            extendedRanges: true,
            // M48: the elevated worker recomputes both controls; the parent
            // must not pre-refuse on its unelevated probe.
            extendedControls: { powerLimitW: true, tempLimitC: true },
          };
        } else if (oldIgcl?.isCapable) {
          unavailableCaps = { ...caps, extendedRanges: await oldIgcl.isCapable() };
        }
        let unavailable = extendedUnavailableRefusal(settings, unavailableCaps, sysmanPowerLimits);
        if (!unavailable && opts?.profileApply === true && unavailableCaps.extendedRanges !== true) {
          // M17d (Run D - the V1-call pin): a profile apply is advanced-
          // gated, so its W/C values route through the bundled 2023 runtime
          // (V1) REGARDLESS of value. The sole M47 exception is a W-unit
          // powerLimitW above EXTENDED_PL_MAX_W with an available Sysman
          // primary seam; in-range W/C values retain the refusal.
          const wc = wcUnitControls(settings, caps.ranges)
            .filter((key) => key !== 'powerLimitW'
              || !isSysmanPrimaryPowerRequest(settings, caps.ranges, sysmanPowerLimits));
          if (wc.length > 0) unavailable = { controls: wc, message: EXTENDED_UNAVAILABLE_MSG };
        }
        if (unavailable && Object.keys(settings).every((key) => unavailable.controls.includes(key))) {
          let state = null;
          try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
          return { result: { ok: false, perControl: extendedUnavailablePerControl(unavailable.controls) }, state, extendedUnavailable: true };
        }
        // M4O (NEW-1): the pre-clamp must NOT silently clamp a profileApply
        // - a profile applies against the driver's TRUE limits
        // (extendedRangesFor), never the mode-gated caps.ranges (stock max
        // 252 would silently reduce a saved 300 W profile). M47 applies the
        // same true-range clamp to a Sysman-primary >315 W request, whose
        // seam owns the value when OldIgcl is unavailable.
        const clampRanges = opts?.profileApply === true || delegatedAdvancedRuntime
          || isSysmanPrimaryPowerRequest(settings, caps.ranges, sysmanPowerLimits)
          ? extendedRangesFor(caps)
          : caps.ranges;
        // M50: reject a learned/native temperature ceiling before this
        // parent clamps settings for either the in-process or elevated path.
        const capabilityRefusal = tempCapabilityRefusal(settings, clampRanges);
        const capabilityControls = capabilityRefusal?.controls ?? [];
        const capabilityPerControl = capabilityRefusal
          ? tempCapabilityPerControl(capabilityRefusal)
          : {};
        const routedSettings = capabilityControls.length > 0
          ? Object.fromEntries(Object.entries(settings).filter(([key]) => !capabilityControls.includes(key)))
          : settings;
        if (capabilityRefusal && Object.keys(routedSettings).length === 0) {
          let state = null;
          try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
          return {
            result: { ok: false, perControl: capabilityPerControl },
            state,
            capabilityCeilingRefused: true,
          };
        }
        const clamped = clampSettings(routedSettings, clampRanges);
        // M2C-C elevation gate: a non-elevated app delegates the apply to
        // the elevated self-worker (one UAC prompt); the elevated app (and
        // mock mode, where applyRunner is null) applies in-process through
        // the routed core (DriverStore runtime <=252 W / <=90 C, bundled
        // 2023 runtime above). The worker runs the SAME core + gate (the
        // request file carries ocMode - the worker's own caps always report
        // extendedRanges, so a caps-keyed gate there would silently clamp).
        // M4-D (PERMANENT acceptance): runApply silently re-sets the
        // driver waiver + retries ONCE when the driver answers waiver-not-set
        // while the persisted acceptance is true (the consent stands - never
        // a dialog, never a dead-end, never a persisted false).
        const out = await runApply({ deviceId, settings: clamped, caps, ocMode: gateMode, profileApply: opts?.profileApply === true, expectedTarget });
        if (!capabilityRefusal) return out;
        const perControl = { ...out.result.perControl, ...capabilityPerControl };
        return withCapabilityFlags({
          ...out,
          result: {
            ...out.result,
            ok: Object.values(perControl).every((per) => per?.ok === true),
            perControl,
          },
        });
      }, { label: 'apply-settings' }),

      'reset-to-defaults': async (deviceId) => withBrokerApplyTransaction(async () => {
        assertValidDeviceId(deviceId);
        // M2C-C: the reset write needs elevation like any other OC write
        // (0-value writes are refused even elevated - reset runs
        // ctlOverclockResetToDefault, which works elevated only). The
        // non-elevated app delegates to the elevated self-worker.
        const target = await backend.getDeviceTarget?.(deviceId);
        const resetPhysicalTarget = physicalTargetOf(target);
        const resetTemperatureKey = acceptedTemperatureKey(deviceId, target?.deviceKey ?? null, resetPhysicalTarget);
        acceptedTemperatureLimits.delete(resetTemperatureKey);
        oldIgcl?.clearAcceptedTemperatureLimitC?.(deviceId, target?.deviceKey ?? null, resetPhysicalTarget);
        let sysmanOffsetReadable = false;
        const readSysmanVoltageOffset = typeof sysmanPowerLimits?.readVoltageOffsetResult === 'function'
          ? (id, physical) => sysmanPowerLimits.readVoltageOffsetResult(id, physical)
          : typeof sysmanPowerLimits?.readVoltageOffset === 'function'
            ? (id, physical) => sysmanPowerLimits.readVoltageOffset(id, physical)
            : null;
        // M26: the legacy Alchemist Sysman voltage target is independent of
        // IGCL's reset-to-default operation. A known unsupported result means
        // the selected GPU has no legacy Sysman voltage target. Every other
        // unreadable result fails closed: otherwise an active offset could
        // survive while Reset reports success. Clear a known negative offset
        // first, then require its exact zero read-back.
        if (readSysmanVoltageOffset) {
          // Protect the Sysman read/clear as one writer operation. Release
          // before resetToDefaults, which takes the same named lock itself.
          // A writer can run in the gap between these two operations; the
          // reset read-back below remains the authority and will fail closed
          // if the combined reset did not reach defaults.
          await applyLock(async () => {
            let prior = null;
            try {
              prior = await readSysmanVoltageOffset(deviceId, resetPhysicalTarget);
            } catch (error) {
              throw new Error(`reset-to-defaults could not read the Sysman voltage offset: ${error instanceof Error ? error.message : String(error)}`);
            }
            if (prior?.errorCode === 'unsupported') return;
            if (prior?.ok !== true || !Number.isFinite(prior.offsetV)) {
              throw new Error(`reset-to-defaults could not verify the Sysman voltage offset: ${prior?.message ?? prior?.errorCode ?? 'read-back unavailable'}`);
            }
            sysmanOffsetReadable = true;
            if (prior.offsetV >= -RESET_VERIFY_EPS) return;
            if (typeof sysmanPowerLimits?.setVoltageOffset !== 'function') {
              throw new Error('reset-to-defaults could not clear the Sysman voltage offset: setter unavailable');
            }
            let clearPayload = { offsetV: 0 };
            try {
              const persisted = await store.loadSettings();
              if (persisted?.waiverAccepted === true) clearPayload = { offsetV: 0, waiverAccepted: true };
            } catch {
              // Keep the minimal clear payload; test seams and already-open
              // helper contexts can still perform the operation without it.
            }
            let clear = null;
            try {
              clear = await sysmanPowerLimits.setVoltageOffset(clearPayload, deviceId, physicalTargetOf(target));
            } catch (err) {
              clear = { ok: false, message: err instanceof Error ? err.message : String(err) };
            }
            if (clear?.ok !== true || !Number.isFinite(clear.offsetV) || Math.abs(clear.offsetV) > RESET_VERIFY_EPS) {
              throw new Error(`reset-to-defaults could not clear the Sysman voltage offset: ${clear?.message ?? 'zero read-back was not verified'}`);
            }
          });
        }
        let state = null;
        let hasWorkerState = false;
        if (applyRunner?.needsWorker?.()) {
          const out = await applyRunner.reset(deviceId, target?.deviceKey ?? null, resetPhysicalTarget);
          state = out?.state ?? null;
          hasWorkerState = true;
        } else {
          await backend.resetToDefaults(deviceId);
        }
        // No success claims without verification (plan §5): confirm the
        // supported OC controls moved to their capability defaults
        // (tolerance-aware). ctlOverclockResetToDefault does NOT touch fan
        // config, so only OC controls are checked. gpuLock is expected
        // unlocked (0,0) after a reset.
        const caps = await backend.getCapabilities(deviceId);
        let diagnostic = 'reset-to-defaults backend state read-back unavailable';
        for (let attempt = 0; attempt < RESET_VERIFY_ATTEMPTS; attempt += 1) {
          if (attempt > 0) await resetVerifyWait(RESET_VERIFY_INTERVAL_MS);
          let readError = null;
          if (!hasWorkerState || attempt > 0) {
            try {
              state = await backend.getCurrentSettings(deviceId);
            } catch (err) {
              state = null;
              readError = err;
            }
          }
          if (!state || typeof state !== 'object') {
            diagnostic = `reset-to-defaults backend state read-back unavailable${readError === null ? '' : `: ${readError instanceof Error ? readError.message : String(readError)}`}`;
            continue;
          }
          const mismatched = [];
          for (const [key, range] of Object.entries(caps.ranges)) {
            const value = state?.[key];
            if (value !== null && value !== undefined && range && !nearlyEqual(value, range.default, RESET_VERIFY_EPS)) {
              mismatched.push(`${key}: read-back ${value} != default ${range.default}`);
            }
          }
          if (sysmanOffsetReadable) {
            let sysmanState = null;
            try {
              sysmanState = await applyLock(() => readSysmanVoltageOffset(deviceId, resetPhysicalTarget));
            } catch {
              // A previously readable companion that becomes unreadable
              // cannot prove that the offset stayed cleared across reset.
            }
            if (sysmanState?.ok !== true || !Number.isFinite(sysmanState.offsetV)) {
              mismatched.push('Sysman voltage offset: read-back unavailable');
            } else if (Math.abs(sysmanState.offsetV) > RESET_VERIFY_EPS) {
              mismatched.push(`Sysman voltage offset: read-back ${sysmanState.offsetV} != 0`);
            }
          }
          if (caps.controls.gpuLock && state?.gpuLock
            && (!nearlyEqual(state.gpuLock.voltageV, 0, RESET_VERIFY_EPS) || !nearlyEqual(state.gpuLock.freqMhz, 0, RESET_VERIFY_EPS))) {
            mismatched.push(`gpuLock: read-back ${state.gpuLock.voltageV}V/${state.gpuLock.freqMhz}MHz != unlocked (0,0)`);
          }
          if (isBattlemageGpuName(caps.deviceName, caps)) {
            const range = caps.controls.vfCurve === true ? caps.vfCurveRange : null;
            const stock = state.vfCurveDefault;
            const live = state.vfCurve;
            const valid = range
              && isValidNativeVfCurve(stock, range)
              && isValidNativeVfCurve(live, range)
              && stock.every((point) => Number.isSafeInteger(Math.round(point.voltageV * 1000))
                && Math.abs(point.voltageV * 1000 - Math.round(point.voltageV * 1000)) <= RESET_VERIFY_EPS
                && Number.isSafeInteger(point.freqMhz))
              && live.every((point) => Number.isSafeInteger(Math.round(point.voltageV * 1000))
                && Math.abs(point.voltageV * 1000 - Math.round(point.voltageV * 1000)) <= RESET_VERIFY_EPS
                && Number.isSafeInteger(point.freqMhz));
            if (!valid) {
              mismatched.push('VF curve: valid STOCK and LIVE read-back unavailable');
              } else if (stock.length !== live.length || !stock.every((point, index) =>
                // Separate native STOCK/LIVE calls can observe different
                // common voltage origins on Battlemage. A reset must retain
                // the exact native spacing and frequencies, not that origin.
                Math.round(point.voltageV * 1000) - Math.round(stock[0].voltageV * 1000)
                  === Math.round(live[index].voltageV * 1000) - Math.round(live[0].voltageV * 1000)
              && point.freqMhz === live[index].freqMhz)) {
              mismatched.push('VF curve: LIVE points do not exactly match STOCK mV/MHz points');
            }
          }
          if (mismatched.length === 0) return { state };
          diagnostic = `reset-to-defaults verification failed: ${mismatched.join('; ')}`;
        }
        throw new Error(diagnostic);
      }, { label: 'reset-to-defaults' }),

      'waiver-get': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const caps = await backend.getCapabilities(deviceId);
        if (caps?.overclockingSupported === false) return { accepted: false, required: false };
        return { accepted: caps.waiverAccepted === true, required: true };
      },

      'waiver-accept': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const caps = await backend.getCapabilities(deviceId);
        if (caps?.overclockingSupported === false) return { accepted: false, required: false };
        // Product path: explicit user acceptance ONLY. Never auto-accept.
        // M2C-C: the driver-side waiver write needs elevation like any other
        // OC write - the non-elevated app delegates to the elevated worker.
        if (applyRunner?.needsWorker?.()) {
          const target = await backend.getDeviceTarget?.(deviceId);
          await applyRunner.waiverAccept(deviceId, target?.deviceKey ?? null, physicalTargetOf(target));
          // S2: the worker accepted on the driver - mirror the acceptance
          // into the parent's in-memory flag so getCapabilities/waiver-get
          // reflect it for the whole session (the worker's state is not
          // visible across the boundary).
          await backend.restoreWaiverState(deviceId, true);
        } else {
          await backend.setWaiverAccepted(deviceId);
        }
        const settings = await store.loadSettings();
        await store.saveSettings({ ...settings, waiverAccepted: true });
        return { accepted: true, required: true };
      },

      'telemetry-start': async (deviceId, options = {}) => {
        const completesHandoff = options?.completesHandoff === true;
        // 1.0.1 no-Intel round: telemetry-start(null) starts the no-device
        // mode (the sentinel-keyed sys-stats-only timer). A real device id
        // is still validated as a non-negative integer.
        if (deviceId === null || deviceId === undefined) {
          if (telemetryTargetHandoff && !completesHandoff) return;
          try { await sysStats.setTarget?.(null); } catch { /* null target is best effort */ }
          markInitialTelemetrySelectionReady();
          settleTelemetryTargetStarts({ includeHandoff: false });
          if (completesHandoff) settleTelemetryTargetHandoff();
          await startNullTelemetry();
          return;
        }
        assertValidDeviceId(deviceId);
        if (telemetryTargetHandoff && !completesHandoff) return;
        await startTelemetry(deviceId, true, completesHandoff);
      },
      'telemetry-latest': async (deviceId) => {
        assertValidDeviceId(deviceId);
        if (telemetryTargetHandoff) return latestTelemetry.get(deviceId) ?? null;
        // A panel opened before the main renderer's boot telemetry call must
        // still receive live data. This is idempotent and shares the same
        // in-flight startup promise as telemetry-start.
        // A snapshot read must not perturb the cadence or advance the mock/
        // native counter; it only starts a missing lane.
        await startTelemetry(deviceId, false);
        return latestTelemetry.get(deviceId) ?? null;
      },
      'overlay-telemetry-start': async (request) => {
        await requestOverlayTelemetry(request);
      },

      'telemetry-stop': async (deviceId, options = {}) => {
        const expectReplacement = options?.expectReplacement === true;
        // 1.0.1 no-Intel round (m3): telemetry-stop(null) is the SYMMETRIC
        // stop for the no-device mode (sentinel key in the shared Map).
        if (deviceId === null || deviceId === undefined) {
          const svc = telemetry.get(NULL_DEVICE_KEY);
          // Invalidate an in-flight start even before it installs its
          // service in the map; otherwise a rollback can be followed by a
          // stale timer appearing after this stop returns.
          telemetryGeneration += 1;
          telemetryStarting.clear();
          holdTelemetryTargetReadinessForHandoff(expectReplacement);
          if (expectReplacement || !initialTelemetrySelectionReady) {
            try { await sysStats.setTarget?.(null); } catch { /* handoff target clear is best effort */ }
          }
          markInitialTelemetrySelectionReady();
          telemetrySelectedTargets.delete(NULL_DEVICE_KEY);
          latestTelemetry.delete(NULL_DEVICE_KEY);
          if (svc) {
            await svc.stop();
            telemetry.delete(NULL_DEVICE_KEY);
          }
          return;
        }
        assertValidDeviceId(deviceId);
        const svc = telemetry.get(deviceId);
        // The map can still be empty while target/provider/service startup
        // awaits. Stop must invalidate that pending start unconditionally.
        telemetryGeneration += 1;
        // The generation is shared by every selected-device startup, so this
        // invalidates all pending startup promises, not only this key. Their
        // finally blocks use identity checks and cannot remove a replacement.
        telemetryStarting.clear();
        holdTelemetryTargetReadinessForHandoff(expectReplacement);
        if (expectReplacement || !initialTelemetrySelectionReady) {
          try { await sysStats.setTarget?.(null); } catch { /* handoff target clear is best effort */ }
        }
        markInitialTelemetrySelectionReady();
        telemetrySelectedTargets.delete(deviceId);
        latestTelemetry.delete(deviceId);
        if (svc) {
          await svc.stop();
          telemetry.delete(deviceId);
        }
      },

      // M188c: Stability Lab owns one cancellable telemetry run. The stable
      // device key is the only target authority; numeric ids stay internal
      // to the current telemetry session.
      'stability-run-start': async (payload) => {
        if (!stabilityService?.start) throw new Error('Stability test is unavailable');
        return stabilityService.start(payload);
      },
      'stability-run-status': async (runId) => {
        if (runId !== undefined && runId !== null && typeof runId !== 'string') throw new Error('stability-run-status: run id must be a string');
        return stabilityService?.status?.(runId) ?? null;
      },
      'stability-run-cancel': async (runId) => {
        if (runId !== undefined && runId !== null && typeof runId !== 'string') throw new Error('stability-run-cancel: run id must be a string');
        return stabilityService?.cancel?.(runId) ?? null;
      },
      'stability-reports-list': async (...args) => {
        if (args.length) throw new Error('stability-reports-list takes no arguments');
        return labStore.list?.() ?? [];
      },
      'stability-report-latest': async (...args) => {
        if (args.length) throw new Error('stability-report-latest takes no arguments');
        return labStore.latest?.() ?? null;
      },

      'overlay-layouts-list': async (...args) => {
        if (args.length) throw new Error('overlay-layouts-list takes no arguments');
        return withLayoutAndSettingsOperation(async () => {
          const snapshot = await overlayLayoutStore?.loadSnapshot?.();
          if (snapshot) {
            if (!snapshot.data || !snapshot.cache || typeof store.acceptSettingsSnapshot !== 'function') {
              throw new Error('Native overlay layout snapshot returned an invalid settings cache');
            }
            store.acceptSettingsSnapshot(snapshot.cache);
            return snapshot.data;
          }
          return await overlayLayoutStore?.load?.() ?? { activeId: null, layouts: [] };
        });
      },
      'overlay-layout-save': async (layout) => withLayoutAndSettingsOperation(() => mutateOverlayLayout('save', layout)),
      'overlay-layout-rename': async ({ id, name } = {}) => withLayoutAndSettingsOperation(() => mutateOverlayLayout('rename', { id, name })),
      'overlay-layout-select': async (id) => withLayoutAndSettingsOperation(() => mutateOverlayLayout('select', id)),
      'overlay-layout-delete': async (id) => withLayoutAndSettingsOperation(() => mutateOverlayLayout('delete', id)),
      'stream-status': async () => obsStream?.status?.() ?? { state: 'disconnected', connected: false },
      'stream-connect': async (payload = {}) => obsStream?.connect?.(payload) ?? { state: 'error', connected: false },
      'stream-disconnect': async () => obsStream?.disconnect?.() ?? { state: 'disconnected', connected: false },
      'stream-scenes': async () => obsStream?.scenes?.() ?? [],
      'stream-scene-set': async ({ sceneId, sceneName } = {}) => obsStream?.setScene?.(sceneId, sceneName),
      'stream-start': async () => obsStream?.startStream?.(),
      'stream-stop': async () => obsStream?.stopStream?.(),
      'stream-microphone-mute': async ({ inputId, muted } = {}) => obsStream?.setMicrophoneMute?.(inputId, muted),
      'stream-duck': async () => obsStream?.duck?.(),
      'stream-duck-restore': async () => obsStream?.restoreDucking?.(),

      // M17d (round-1 S2): the vendor-lane STATIC-INFO read - the no-Intel
      // dashboard VRAM/Compute rows' source ({ vramBytes, computeCores } -
      // the NVML total + core count; honest nulls when the lane has no
      // source: no vendor adapter, an absent DLL, or a vendor without the
      // field - ADL). Starts the lane if needed (the same lazy resolution
      // the no-device telemetry hook uses - idempotent). Never throws: a
      // lane failure degrades to the honest nulls (the renderer then falls
      // back to the OS controller bytes / the '-' rows).
      'vendor-info:get': async (...args) => {
        if (args.length > 1) throw new Error('vendor-info:get takes at most a device id');
        const explicitDeviceId = args.length === 1;
        let target = null;
        let osController = null;
        let gpuVendor = null;
        let computeUnits = null;
        try {
          target = args.length === 1 && Number.isInteger(args[0])
            ? await backend.getDeviceTarget?.(args[0]) : null;
          const controllers = typeof sysinfo?.get === 'function'
            ? (await sysinfo.get())?.videoControllers ?? []
            : sysinfo?.videoControllers ?? [];
          const vendorControllers = controllers.filter((controller) => /VEN_(?:1002|10DE)/i.test(String(controller?.pnpDeviceId ?? '')));
          if (explicitDeviceId && !target) return { vramBytes: null, computeCores: null, computeUnits: null };
          if (!explicitDeviceId && vendorControllers.length !== 1) {
            return { vramBytes: null, computeCores: null, computeUnits: null };
          }
          const targetPnp = String(target?.pnpDeviceId ?? target?.osController?.pnpDeviceId ?? '').trim().toUpperCase();
          osController = target?.osController
            ?? controllers.find((controller) => targetPnp
              && String(controller?.pnpDeviceId ?? '').trim().toUpperCase() === targetPnp)
            ?? (!explicitDeviceId ? vendorControllers[0] : null)
            ?? null;
          const pnpDeviceId = target?.pnpDeviceId ?? osController?.pnpDeviceId;
          gpuVendor = target?.gpuVendor === 'amd' || /VEN_1002/i.test(String(pnpDeviceId ?? ''))
            ? 'amd'
            : target?.gpuVendor === 'nvidia' || /VEN_10DE/i.test(String(pnpDeviceId ?? ''))
              ? 'nvidia' : null;
          computeUnits = gpuVendor === 'amd'
            ? amdComputeUnitsOf(target?.name ?? osController?.name)
            : null;
          const lane = target && typeof vendorTelemetry.startFor === 'function'
            ? await vendorTelemetry.startFor(target, { owner: 'static' })
            : await vendorTelemetry.start();
          if (!lane || typeof lane.deviceInfo !== 'function') {
            return { vramBytes: null, computeCores: null, computeUnits };
          }
          const info = await lane.deviceInfo();
          const vramBytes = typeof info?.vramBytes === 'number' && Number.isFinite(info.vramBytes) && info.vramBytes > 0
            ? Math.floor(info.vramBytes)
            : null;
          const computeCores = typeof info?.computeCores === 'number' && Number.isFinite(info.computeCores) && info.computeCores > 0
            ? Math.floor(info.computeCores)
              : null;
          return { vramBytes, computeCores, computeUnits };
        } catch {
          return { vramBytes: null, computeCores: null, computeUnits };
        }
      },

      // M3-A: the registry-hacks catalog (Tweaks page) - read-side only.
      // Real reg.exe queries in the product path (no elevation); the default
      // adapter is the MOCK so tests and --ui-verify never touch the real
      // registry. The M3-B apply channel is 'registry-apply'.
      'registry-catalog': async (...args) => {
        assertNoPayload(args, 'registry-catalog');
        return catalogAdapter.get();
      },

      // M3-B: apply one catalog action ELEVATED (Enable/Disable/Revert per
      // the entry's apply descriptor). The default adapter is the MOCK
      // (never spawns PowerShell, never elevates); ipc.js injects the real
      // adapter in the product path - every write then runs in an elevated
      // PowerShell (one UAC per action) and the result reports per-step
      // truth (including the UAC-cancel and partial-failure paths - no
      // silent partial state, no auto-revert). The entry's apply descriptor
      // is resolved HERE from the catalog: the renderer supplies only
      // entryId + action, never raw commands.
      'registry-apply': async (entryId, action) => {
        if (typeof entryId !== 'string' || entryId.length === 0) {
          throw new Error('registry-apply: entryId must be a non-empty string');
        }
        if (typeof action !== 'string' || !['enable', 'disable', 'revert'].includes(action)) {
          throw new Error('registry-apply: action must be one of enable, disable, revert');
        }
        return registryApplyAdapter.apply(entryId, action);
      },

      // Startup (start-with-windows / apply-at-boot) state (M2b/M4-D2).
      // Packaged Windows startup.set uses the verified elevated logon task;
      // dev/mock retains the HKCU Run adapter and never touches the real
      // registry in tests/ui-verify.
      'startup-get': async (...args) => {
        assertNoPayload(args, 'startup-get');
        const raw = await startup.get();
        // M4-D2 derivation: ONE startup registration serves both toggles. Its
        // verified existence means the app starts at logon; the toggle semantics are
        // composed HERE from the persisted settings:
        //   startWithWindows = registration exists AND the Settings toggle is on;
        //   applyOnBoot = registration exists AND the profile's start-at-boot is
        //   on AND an active profile exists.
        const settings = await store.loadSettings();
        let hasActiveProfile = Boolean(settings.activeProfileId);
        try {
          hasActiveProfile = activeProfileEntries(settings, await store.loadProfiles()).length > 0 || hasActiveProfile;
        } catch {
          // Keep the legacy scalar fallback if the profile list is temporarily
          // unavailable; the persisted intent remains authoritative.
        }
        const composed = {
          startWithWindows: raw.valueExists === true && settings.startWithWindows === true,
          applyOnBoot: raw.valueExists === true
            && settings.ocOnBoot === true
            && hasActiveProfile,
        };
        // Packaged Windows builds expose the verified registration mechanism
        // so the renderer can explain the one-time elevated task setup. Keep
        // the legacy mock/Run shape unchanged for existing consumers.
        if (raw.registration) composed.registration = raw.registration;
        return composed;
      },

      // M4-D2: enable/disable the configured startup registration (the bare
      // Run value in dev/legacy mode; an elevated task in packaged Windows).
      // Validates the boolean and returns the composed state.
      'startup-set': async (enabled) => {
        if (typeof enabled !== 'boolean') throw new Error('startup-set: enabled must be a boolean');
        await startup.set(enabled);
        return handlers['startup-get']();
      },

      // RTSS has an independent per-user Run value. Unlike Arc Power startup,
      // this path never elevates and enabling is persisted only after the
      // adapter has verified the registry write.
      'rtssStartupGet': async (...args) => {
        assertNoPayload(args, 'rtssStartupGet');
        await settingsSaveQueue;
        const state = await rtssStartup.get();
        const settings = await store.loadSettings();
        return { ...state, rtssOnBoot: settings.rtssOnBoot === true };
      },
      'rtssStartupSet': async (enabled) => {
        if (typeof enabled !== 'boolean') throw new Error('rtssStartupSet: enabled must be a boolean');
        return queueSettingsSave(async () => {
          const current = await store.loadSettings();
          const state = await rtssStartup.set(enabled);
          await store.saveSettings({ ...current, rtssOnBoot: enabled });
          return { ...state, rtssOnBoot: enabled };
        });
      },

      // M4-D: the system-info read (CPU card + the VRAM enrichment
      // source). Read-side only, cached at boot in the product path; the
      // default adapter is the MOCK fixture (tests/--ui-verify never spawn
      // PowerShell).
      'sysinfo:get': async (...args) => {
        assertNoPayload(args, 'sysinfo:get');
        // Defensive: the adapter shape ({ get }) is the contract, but the
        // raw result would be a silent-empty CPU card if ever passed
        // directly (the M4-D product bug) - accept both.
        return typeof sysinfo.get === 'function' ? sysinfo.get() : sysinfo;
      },

      // Explicit one-shot read-only Intel-driver PCIe state check. Electron
      // has no live driver path: this dev-only compatibility handler answers
      // honestly unavailable and never probes hardware.
      'pcie:check-link': async (...args) => {
        if (args.length !== 1 || !args[0] || typeof args[0] !== 'object' || Array.isArray(args[0])) {
          throw new Error('pcie:check-link expects one request');
        }
        const request = args[0];
        const raw = request.bdf;
        const bdf = raw && typeof raw === 'object' && !Array.isArray(raw) ? {
          domain: Number.isInteger(raw.domain) ? raw.domain : null,
          bus: Number.isInteger(raw.bus) ? raw.bus : 0,
          device: Number.isInteger(raw.device) ? raw.device : 0,
          function: Number.isInteger(raw.function) ? raw.function : 0,
        } : null;
        return {
          v: 1,
          kind: 'unsupported',
          target: {
            deviceKey: typeof request.deviceKey === 'string' ? request.deviceKey : '',
            bdf,
            driverVersion: typeof request.driverVersion === 'string' ? request.driverVersion : null,
            generation: Number.isInteger(request.generation) ? request.generation : 0,
          },
          reason: 'driver-unavailable',
          source: 'sysman',
          snapshot: true,
          capturedAt: Date.now(),
        };
      },

      // M4-D: the integrated-title-bar window controls. No payload;
      // the ops are injected (default no-ops in tests; main.js wires the
      // real BrowserWindow in the product path, counting probes in
      // --ui-verify mode).
      'window-minimize': async (...args) => {
        assertNoPayload(args, 'window-minimize');
        await windowOps.minimize();
      },

      'window-maximize-toggle': async (...args) => {
        assertNoPayload(args, 'window-maximize-toggle');
        await windowOps.maximizeToggle();
      },

      'window-close': async (...args) => {
        assertNoPayload(args, 'window-close');
        await windowOps.close();
      },

      // M5/M6: the software-overlay ops (the windowOps pattern). 'overlay:
      // get-state' is the Overlay page's every-render read (the
      // hotkeyRegistered flag + the geometry); 'overlay:toggle' is the
      // SHORTCUT flip (M7b fix 5): gated on the persisted master
      // overlayEnabled - while the master is OFF it does NOTHING (no
      // window change, no persist), and when ON it flips the SESSION
      // visibility only, NEVER writing overlayEnabled (the Overlay-page
      // toggle is its only writer - the hotkey and the toggle work
      // independently). No payload; the ops are injected (the DEFAULT is
      // the honest "no overlay window" state; main.js wires the real
      // overlay handle).
      'overlay:get-state': async (...args) => {
        assertNoPayload(args, 'overlay:get-state');
        return overlayOps.getState();
      },

      'overlay:toggle': async (...args) => {
        assertNoPayload(args, 'overlay:toggle');
        await overlayOps.toggle();
        return overlayOps.getState();
      },
      'overlay-resize': async (deviceCount) => {
        if (!Number.isInteger(deviceCount) || deviceCount < 1 || deviceCount > 32) {
          throw new Error('overlay device count must be an integer from 1 to 32');
        }
        await overlayOps.resize(deviceCount);
      },

      // M23: the ADVANCED-overlay ops (the overlayOps pattern, new names -
      // the AMD-Adrenaline-style interactive side panel). 'advanced-overlay:
      // get-state' is the panel's every-render read (exists/visible/bounds +
      // the persisted enabled master + the live hotkeyRegistered flag from
      // the SECOND hotkey seam); 'advanced-overlay:toggle' is the SHORTCUT
      // flip (M7b fix-5 semantics): gated on the persisted
      // advancedOverlayEnabled master - while the master is OFF it does
      // NOTHING (no window change, no persist), and when ON it flips the
      // SESSION visibility only, NEVER writing advancedOverlayEnabled (the
      // Overlay-view toggle is its only writer). No payload; the ops are
      // injected (the DEFAULT is the honest "no panel" state; main.js wires
      // the real panel handle).
      'advanced-overlay:get-state': async (...args) => {
        assertNoPayload(args, 'advanced-overlay:get-state');
        return advancedOverlayOps.getState();
      },

      'advanced-overlay:toggle': async (...args) => {
        assertNoPayload(args, 'advanced-overlay:toggle');
        await advancedOverlayOps.toggle();
        return advancedOverlayOps.getState();
      },

      // M23: the panel's custom CLOSE button - a DEDICATED channel (the
      // main window is never closed by the panel - reusing 'window-close'
      // would let the panel drive windowOps.close() which targets the main
      // window). The op is injected (the DEFAULT is a no-op); main.js wires
      // it to the panel handle's session hide.
      'advanced-overlay:close': async (...args) => {
        assertNoPayload(args, 'advanced-overlay:close');
        await advancedOverlayClose();
      },

      // M4-H (D1): the sidebar GitHub link - open a URL in the default
      // browser via the injected shell.openExternal op. STRICT validation
      // (S3): new URL() + protocol https: + hostname github.com + the
      // pathname is exactly '/YamsSE/Arc-Power' or a '/YamsSE/Arc-Power/'
      // prefix - NEVER a string-prefix check (host-boundary tricks like
      // 'github.com.evil.example' or 'github.com@evil.example' must fail).
      'open-external': async (url) => {
        if (typeof url !== 'string' || url.length === 0) {
          throw new Error('open-external: url must be a non-empty string');
        }
        let parsed;
        try {
          parsed = new URL(url);
        } catch {
          throw new Error('open-external: url is not a valid URL');
        }
        if (parsed.protocol !== 'https:' || parsed.hostname !== 'github.com') {
          throw new Error('open-external: only https://github.com links are allowed');
        }
        if (parsed.pathname !== '/YamsSE/Arc-Power' && !parsed.pathname.startsWith('/YamsSE/Arc-Power/')) {
          throw new Error('open-external: only the Arc-Power repository is allowed');
        }
        await openExternal(parsed.toString());
      },

      // Display-driver registry date (M2b-B, read-only): never touches the
      // registry in mock mode - the default adapter returns the fixture.
      'driver-info': async (...args) => {
        assertNoPayload(args, 'driver-info');
        return driverInfo.get();
      },

      // App version for the header line (M2C-B B3, read-only): the product
      // path injects electron's app.getVersion(); the default reads
      // package.json so tests and --ui-verify never need electron. The
      // commit rides the same payload (full hash, '-dirty', or 'unknown').
      'app-version': async (...args) => {
        assertNoPayload(args, 'app-version');
        return { version: appVersion, commit: buildCommit };
      },

      // M4-E (build kind, read-only): which distribution this process is -
      // 'installed' (packaged, no PORTABLE_EXECUTABLE_DIR - the elevated
      // ArcPowerBootApply task story), 'portable' (the portable wrapper set
      // PORTABLE_EXECUTABLE_DIR - unelevated in-app applies), or 'dev' (the
      // dev tree / tests). The Settings card's start-with-Windows hint text
      // differentiates by it. The default is 'dev' (tests); main.js injects
      // the real kind.
      'app:build-info': async (...args) => {
        assertNoPayload(args, 'app:build-info');
        return { kind: buildKind };
      },

      // Maintenance actions are restricted to an enum at the main-process
      // boundary. The operation is injected by main.js; mock/default handlers
      // retain an honest no-op result.
      'app:maintenance-restart': async (action, ...rest) => {
        if (rest.length !== 0 || !['clear-cache', 'reset', 'reset-with-drivers'].includes(action)) {
          throw new Error('app:maintenance-restart requires a valid maintenance action');
        }
        const out = await appLifecycle.maintenanceAndRestart?.(action)
          ?? (action === 'clear-cache' ? await appLifecycle.clearCacheAndRestart() : { ok: false, restarting: false });
        if (!out || typeof out.ok !== 'boolean' || typeof out.restarting !== 'boolean') {
          throw new Error('app lifecycle returned an invalid maintenance result');
        }
        return out;
      },

      // M52 compatibility: callers of the original clear-cache action keep
      // the same no-argument contract and now delegate to maintenance.
      'app:clear-cache-restart': async (...args) => {
        assertNoPayload(args, 'app:clear-cache-restart');
        const out = appLifecycle.maintenanceAndRestart
          ? await appLifecycle.maintenanceAndRestart('clear-cache')
          : await appLifecycle.clearCacheAndRestart();
        if (!out || typeof out.ok !== 'boolean' || typeof out.restarting !== 'boolean') {
          throw new Error('app lifecycle returned an invalid maintenance result');
        }
        return out;
      },

      // M4N (A.1): the window-path boot apply's outcome record ({ ok,
      // detail, at } or null when no boot apply ran this session). M16:
      // the record no longer drives the dashboard OC Status row (the row
      // derives its stock-state verdict from the driver read-back) - it is
      // kept for the boot fetch contract + the boot-apply ui-verify pins.
      // The mock-only mock:run-boot-apply channel deliberately does NOT
      // update this record - the mid-session probe leaves the OC row as the
      // boot outcome (documented decision).
      'boot-apply-outcome': async (...args) => {
        assertNoPayload(args, 'boot-apply-outcome');
        return bootApplyOutcome();
      },

      // M2C-C elevation state (read-only, cached koffi probe - no spawn):
      // `elevated` = this process runs as administrator; `workerApply` =
      // applies go through the elevated self-worker (product path, not
      // elevated). The renderer uses `workerApply` to show the
      // "Administrator approval is needed" toast before the UAC prompt.
      'app-elevated': async (...args) => {
        assertNoPayload(args, 'app-elevated');
        const elevated = isElevated();
        return { elevated, workerApply: applyRunner?.needsWorker?.() === true };
      },

      // M25: auto-update check (GitHub Releases). The build kind selects the
      // matching release asset, so portable builds never download an
      // installer (and installed builds never download a portable wrapper).
      'update:check': async (...args) => {
        if (args.length > 1 || (args.length === 1 && (typeof args[0] !== 'object' || args[0] === null || Array.isArray(args[0])))) {
          throw new Error('update:check intent must be startup or manual');
        }
        const intent = args[0]?.intent ?? 'startup';
        if (intent !== 'startup' && intent !== 'manual') throw new Error('update:check intent must be startup or manual');
        if (buildKind !== 'installed' && buildKind !== 'portable') return { available: false };
        if (typeof startupUpdateCheck === 'function') {
          return startupUpdateCheck({ buildKind, intent });
        }
        const { checkForUpdates } = await import('./auto-update.js');
        return checkForUpdates({ buildKind });
      },

      // First-launch changelog: fixture only under the RID_MOCK_CHANGELOG=1
      // opt-in; the dev/mock broker otherwise answers null without touching
      // the network. Packaged builds fetch through the dedicated helper
      // (never the updater result/cache).
      'changelog:latest': async (...args) => {
        // Optional single version/tag argument (Settings "What's new" asks
        // for the running version's exact release); no-arg stays the boot
        // latest-release fetch. Anything else is a contract error.
        let requestedVersion = null;
        if (args.length === 1) {
          if (typeof args[0] !== 'string' || args[0].length === 0) {
            throw new Error('changelog:latest expects no payload or one version string');
          }
          requestedVersion = args[0];
        } else if (args.length !== 0) {
          throw new Error('changelog:latest expects no payload or one version string');
        }
        if (process.env.RID_MOCK_CHANGELOG !== '1' && buildKind === 'dev') return null;
        const { fetchLatestChangelog, fetchChangelogByTag } = await import('./auto-update.js');
        return requestedVersion === null
          ? fetchLatestChangelog()
          : fetchChangelogByTag(requestedVersion);
      },

      // M25: download an update asset and return only its opaque main-process receipt.
      // The https check here is SHAPE-ONLY: the authoritative asset-identity
      // check (the URL must be the asset selected by the latest main-process
      // release check) lives in downloadUpdate in auto-update.js, which
      // compares the URL against the checked-assets map that checkForUpdates
      // populates. That map is module-private to auto-update.js, so this
      // handler cannot repeat the comparison without widening the updater's
      // public surface; every accepted call still goes through downloadUpdate
      // below, so an arbitrary https URL is rejected before any network I/O.
      'update:download': async (assetUrl) => {
        if (typeof assetUrl !== 'string' || !assetUrl.startsWith('https://')) {
          throw new Error('invalid asset URL');
        }
        const downloadUpdate = updateDownloadOperation
          ?? (await import('./auto-update.js')).downloadUpdate;
        const receipt = await downloadUpdate(assetUrl, (progress) => {
          if (!progress || typeof progress !== 'object') return;
          emit('update:download-progress', {
            downloadedBytes: progress.downloadedBytes,
            totalBytes: progress.totalBytes,
            percent: Number.isFinite(progress.percent) ? Math.max(0, Math.min(100, Math.round(progress.percent))) : null,
          });
        }, buildKind);
        return { ok: true, token: receipt.token };
      },

      // M25: install a downloaded update and quit the app. The main process
      // validates the main-owned receipt and file digest before handoff.
      'update:install': async (token) => {
        if (typeof token !== 'string') throw new Error('missing update receipt');
        const { installUpdate } = await import('./auto-update.js');
        await installUpdate(token, { buildKind, portableWrapperPath });
      },

      // FPS/frametime via native RTSS shared memory. The default adapter is
      // the mock (always null); the product path injects the RTSS lane first
      // and the DXGI adapter remains the honest fallback when RTSS is absent
      // or a target process is not hooked. Never throws.
      // M10a: the sample COMPOSES the foreground-window Graphics-API badge -
      // the fpsAdapter's own api field (the RID_MOCK_API=1 mock fixture)
      // wins, otherwise the injected detector answers (the DEFAULT is the
      // null-returning detector - the determinism seam; the real koffi
      // probe runs only in the product path).
      'fps-poll': async (deviceId) => {
        assertValidDeviceId(deviceId);
        const laneSample = fpsLane ? await fpsLane.poll(deviceId) : null;
        const sample = laneSample !== null ? laneSample : await fpsAdapter.poll(deviceId);
        if (sample === null || typeof sample !== 'object') return null;
        // M10a: the foreground-window Graphics-API badge composition. The
        // sample's own api field wins, otherwise the injected detector
        // answers (the DEFAULT is the null-returning detector - the
        // determinism seam; the real koffi probe runs only in the product
        // path).
        // RTSS supplies a native API id when its v2.10+ flags are available;
        // otherwise the foreground module detector remains the fine-grained
        // fallback. Unknown values leave the overlay API row empty.
        const api = sample.api ?? (await foregroundApi.detect()) ?? null;
        return { ...sample, api };
      },

      // M4-D2: Monitoring "Log to file" - append one log line for a
      // full telemetry sample (the pushed sample incl. the 4 system-stats
      // fields + fps). The payload is validated as a plain object; the
      // writer appends the line (header on first open) and never throws -
      // IO errors are reported as { ok: false, error } so the renderer can
      // show an honest note instead of a crash.
      'monitor-log-append': async (sample) => {
        if (typeof sample !== 'object' || sample === null || Array.isArray(sample)) {
          throw new Error('monitor-log-append: sample must be a plain object');
        }
        return monitorLog.append(sample);
      },

      // Monitoring "Log to file" folder picker: the host resolves the
      // effective directory; the renderer never sends a path per sample.
      // The injected chooser defaults to null (tests/mock never dialog).
      'monitor-log-choose-folder': async (...args) => {
        assertNoPayload(args, 'monitor-log-choose-folder');
        let effectiveDir = '';
        try {
          const fromWriter = typeof monitorLog?.resolveDir === 'function'
            ? monitorLog.resolveDir()
            : (typeof monitorLog?.getDir === 'function' ? monitorLog.getDir() : undefined);
          effectiveDir = (typeof fromWriter === 'string' && fromWriter)
            || normalizeMonitorLogDir(store?.loadSettingsSync?.()?.monitorLogDir)
            || process.env.RID_MOCK_LOG_DIR
            || '';
        } catch { effectiveDir = ''; }
        const selected = normalizeMonitorLogDir(await chooseMonitorLogDirectory(effectiveDir || undefined));
        if (selected === undefined) return { canceled: true, dir: effectiveDir };
        fs.mkdirSync(selected, { recursive: true });
        return { canceled: false, dir: selected };
      },

      // M99: Recording remains a narrow main-owned surface. Renderer input
      // is only a normalized settings patch or an opaque clip id; paths and
      // child-process arguments are resolved here.
      'recording-settings-get': async (...args) => {
        assertNoPayload(args, 'recording-settings-get');
        return recordingStore?.settings?.() ?? normalizeRecordingSettings({});
      },
      'recording-settings-save': async (patch) => {
        const nextPatch = recordingPatch(patch);
        if (nextPatch.location) fs.mkdirSync(nextPatch.location, { recursive: true });
        const settings = recordingStore?.saveSettings ? await recordingStore.saveSettings(nextPatch) : normalizeRecordingSettings(nextPatch);
        const hotkeys = await refreshRecordingHotkeys() ?? getRecordingHotkeyState();
        return { settings, hotkeys };
      },
      'recording-runtime-probe': async (...args) => {
        assertNoPayload(args, 'recording-runtime-probe');
        if (!recordingEngine?.probe) return { available: false, running: false, mode: null, startedAt: null, error: 'Bundled ascent-obs runtime is unavailable', encoders: [], audioInputs: [], audioOutputs: [], hotkeys: getRecordingHotkeyState() };
        return { ...(await recordingEngine.probe()), hotkeys: getRecordingHotkeyState() };
      },
      'recording-runtime-acquire': async (...args) => {
        assertNoPayload(args, 'recording-runtime-acquire');
        return recordingRuntimeAcquire();
      },
      'recording-runtime-release': async (...args) => {
        assertNoPayload(args, 'recording-runtime-release');
        return recordingRuntimeRelease();
      },
      'recording-status': async (...args) => {
        assertNoPayload(args, 'recording-status');
        return { ...(recordingEngine?.getState?.() ?? { available: false, running: false, mode: null, startedAt: null, error: 'Bundled ascent-obs runtime is unavailable', encoders: [], audioInputs: [], audioOutputs: [] }), hotkeys: getRecordingHotkeyState() };
      },
      'recording-start': async (...args) => {
        assertNoPayload(args, 'recording-start');
        if (!recordingEngine?.startRecording || !recordingStore) throw new Error('Recording engine is not available');
        try {
          const settings = await recordingStore.settings();
          const location = recordingAbsolutePath(settings.location, 'location');
          fs.mkdirSync(location, { recursive: true });
          const outputPath = collisionSafeRecordingPath(location, 'recording', { exists: (candidate) => fs.existsSync(candidate) });
          const state = await recordingEngine.startRecording({ ...settings, outputPath });
          return { state, outputPath: path.basename(outputPath) };
        } catch (error) {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          throw error;
        }
      },
      'recording-stop': async (...args) => {
        if (args.length > 1 || (args.length === 1 && args[0] !== undefined && args[0] !== null && args[0] !== 'video' && args[0] !== 'replay')) throw new Error('recording-stop: mode must be video or replay');
        if (!recordingEngine?.stop) throw new Error('Recording engine is not available');
        const state = await recordingEngine.stop(args[0] ?? null);
        if (args[0] === 'replay') {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          return state;
        }
        // Ordinary recordings finish through STOP rather than the replay-save
        // channel. Consume the bounded APM completion envelope here so those
        // clips get the same editor telemetry as Instant Replay clips.
        const completed = recordingEngine.takeCompletedCapture?.('video');
        if (!completed || !recordingStore?.recordClip) {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          return state;
        }
        try {
          const settings = await recordingStore.settings();
          const location = recordingAbsolutePath(settings.location, 'location');
          const outputPath = path.resolve(completed.outputPath);
          if (path.dirname(outputPath) !== path.resolve(location)) {
            await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
            return state;
          }
          const metadata = await persistReplayClipMetadata({
            recordingStore,
            recordingRoot: location,
            outputPath,
            readyPayload: completed,
          });
          const result = { ...state, completedClip: metadata.clip ?? null };
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          return result;
        } catch {
          // Stopping a recording remains successful even when the optional
          // metadata write is unavailable; the file is still in the library.
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          return state;
        }
      },
      'recording-replay-start': async (...args) => {
        assertNoPayload(args, 'recording-replay-start');
        if (!recordingEngine?.startReplay || !recordingStore) throw new Error('Recording engine is not available');
        try {
          const settings = await recordingStore.settings();
          const location = recordingAbsolutePath(settings.location, 'location');
          fs.mkdirSync(location, { recursive: true });
          // Replay mode keeps only the rolling buffer. It must not receive a
          // normal file-output path, otherwise stopping the buffer can create a
          // full-session recording alongside the intended clips.
          const state = await recordingEngine.startReplay({ ...settings });
          return { state, outputPath: null };
        } catch (error) {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
          throw error;
        }
      },
      'recording-auto-start': async (...args) => {
        assertNoPayload(args, 'recording-auto-start');
        if (!recordingLifecycle?.autoStartInstantReplay) return { started: false, reason: 'unavailable', state: recordingEngine?.getState?.() ?? null };
        try {
          return await recordingLifecycle.autoStartInstantReplay();
        } finally {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
        }
      },
      'recording-clip-save': async (payload = {}) => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('recording-clip-save: payload must be an object');
        if (!recordingEngine?.saveReplayClip || !recordingStore) throw new Error('Recording engine is not available');
        try {
          const settings = await recordingStore.settings();
          const location = recordingAbsolutePath(settings.location, 'location');
          const requestedDurationMs = Number(payload.headDurationMs);
          const configuredDurationMs = Number(settings.replayLengthSec) * 1000;
          const headDurationMs = Number.isFinite(requestedDurationMs) && requestedDurationMs > 0
            ? Math.min(3600000, Math.round(requestedDurationMs))
            : configuredDurationMs;
          fs.mkdirSync(location, { recursive: true });
          const outputPath = collisionSafeRecordingPath(location, 'clip', { exists: (candidate) => fs.existsSync(candidate) });
          const response = await recordingEngine.saveReplayClip({ path: outputPath, headDuration: headDurationMs, thumbnailFolder: location });
          const responsePath = typeof response?.path === 'string' && path.dirname(path.resolve(response.path)) === path.resolve(location)
            ? response.path
            : outputPath;
          const metadata = await persistReplayClipMetadata({
            recordingStore,
            recordingRoot: location,
            outputPath: responsePath,
            readyPayload: response,
          });
          return {
            response,
            outputPath: path.basename(responsePath),
            clip: metadata.clip,
            markerMapping: metadata.markerMapping,
            instantReplaySave: recordingEngine.getState?.().instantReplaySave ?? null,
          };
        } finally {
          await Promise.resolve(recordingRuntimeShutdownIfIdle()).catch(() => {});
        }
      },
      'recording-marker-add': async (payload = {}) => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('recording-marker-add: payload must be an object');
        if (!recordingStore?.addMarker || !recordingEngine?.getState) throw new Error('Recording markers are unavailable');
        const state = recordingEngine.getState();
        const active = state?.activeModes?.replay === true || state?.activeModes?.video === true || state?.running === true;
        if (!active) throw new Error('Start recording or Instant Replay before adding a marker');
        const sessionId = recordingSessionIdOf(state);
        if (!sessionId) throw new Error('The active recording session has no stable identity');
        const settings = await recordingStore.settings();
        if (settings.replayMarkersEnabled === false) throw new Error('Replay markers are disabled');
        const atMs = Number.isFinite(payload.atMs) ? payload.atMs : Math.max(0, Date.now() - Number(state.startedAt ?? Date.now()));
        return recordingStore.addMarker({ sessionId, atMs, label: payload.label });
      },
      'recording-editor-start': async (payload = {}) => {
        if (!recordingEditor?.start) throw new Error('Recording editor is unavailable');
        return recordingEditor.start(payload);
      },
      'recording-editor-audio': async (sourceId) => {
        if (!recordingEditor?.audio) throw new Error('Recording editor is unavailable');
        return recordingEditor.audio(sourceId);
      },
      'recording-editor-status': async (jobId) => {
        if (!recordingEditor?.status) throw new Error('Recording editor is unavailable');
        return recordingEditor.status(jobId);
      },
      'recording-editor-cancel': async (jobId) => {
        if (!recordingEditor?.cancel) throw new Error('Recording editor is unavailable');
        return recordingEditor.cancel(jobId);
      },
      'recording-editor-open': async (jobId) => {
        if (!recordingEditor?.open) throw new Error('Recording editor is unavailable');
        return recordingEditor.open(jobId);
      },
      'recording-editor-share': async (jobId) => {
        if (!recordingEditor?.share) throw new Error('Recording editor is unavailable');
        return recordingEditor.share(jobId);
      },
      'recording-editor-copy': async (jobId) => {
        if (!recordingEditor?.copy) throw new Error('Recording editor is unavailable');
        return recordingEditor.copy(jobId);
      },
      'recording-editor-folder': async (jobId) => {
        if (!recordingEditor?.folder) throw new Error('Recording editor is unavailable');
        return recordingEditor.folder(jobId);
      },
      'recording-markers-list': async (payload) => {
        if (payload !== undefined && (!payload || typeof payload !== 'object' || Array.isArray(payload))) throw new Error('recording-markers-list: payload must be an object');
        return recordingStore?.listMarkers?.({ sessionId: typeof payload?.sessionId === 'string' ? payload.sessionId : null }) ?? [];
      },
      'recording-clips-list': async (...args) => {
        assertNoPayload(args, 'recording-clips-list');
        if (!recordingStore) return [];
        const clips = recordingStore.scanClips ? await recordingStore.scanClips() : await recordingStore.listClips();
        return clips.map((clip) => {
          const thumbnailUrl = mediaThumbnailUrl(clip?.id);
          return thumbnailUrl ? { ...clip, thumbnailUrl } : clip;
        });
      },
      'recording-storage-info': async (...args) => {
        assertNoPayload(args, 'recording-storage-info');
        if (!recordingStore) return { location: '', freeBytes: null, totalBytes: null };
        const settings = await recordingStore.settings();
        const location = recordingAbsolutePath(settings.location, 'location');
        return { location, ...recordingStorageSnapshot(location) };
      },
      'recording-capture-targets': async (...args) => {
        if (args.length > 1 || (args.length === 1 && typeof args[0] !== 'boolean')) throw new Error('recording-capture-targets: refresh must be boolean');
        return recordingCaptureTargets ? recordingCaptureTargets(args[0] === true) : { displays: [], windows: [] };
      },
      'recording-processes-list': async (...args) => {
        assertNoPayload(args, 'recording-processes-list');
        return recordingProcessList ? recordingProcessList() : listWindowsRecordingProcesses();
      },
      'recording-choose-folder': async (...args) => {
        assertNoPayload(args, 'recording-choose-folder');
        const selected = await chooseRecordingDirectory();
        if (!selected) return { canceled: true, settings: await recordingStore.settings() };
        const location = recordingAbsolutePath(selected, 'location');
        fs.mkdirSync(location, { recursive: true });
        // Folder browsing only stages the path in the renderer. Recording
        // settings use the same explicit Apply contract as Graphics/Tuning;
        // do not persist this selection before the user confirms it.
        return { canceled: false, location, settings: await recordingStore.settings() };
      },
      'recording-open-folder': async (...args) => {
        assertNoPayload(args, 'recording-open-folder');
        const settings = await recordingStore.settings();
        const location = recordingAbsolutePath(settings.location, 'location');
        fs.mkdirSync(location, { recursive: true });
        await openRecordingFolder(location);
        return { ok: true };
      },
      'recording-clip-url': async (id) => {
        if (!isOpaqueClipId(id)) throw new Error('recording-clip-url: invalid clip id');
        if (!recordingStore || !(await recordingStore.clipById(id))) throw new Error('recording-clip-url: clip not found');
        const url = mediaClipUrl(id);
        if (!url) throw new Error('recording-clip-url: invalid clip id');
        return url;
      },
      'recording-clip-copy': async (id) => {
        if (!isOpaqueClipId(id)) throw new Error('recording-clip-copy: invalid clip id');
        if (!recordingStore) throw new Error('Recording storage is unavailable');
        const clip = await recordingStore.clipById(id);
        if (!clip) throw new Error('recording-clip-copy: clip not found');
        const settings = await recordingStore.settings();
        const location = recordingAbsolutePath(settings.location, 'location');
        const filePath = resolveSafeRecordingPath(location, clip.relativePath);
        if (!filePath) throw new Error('recording-clip-copy: clip path is unsafe');
        if (!(await recordingCopyFile(filePath))) throw new Error('recording-clip-copy: could not copy clip');
        return { ok: true };
      },
      'recording-clip-delete': async (id) => {
        if (!isOpaqueClipId(id)) throw new Error('recording-clip-delete: invalid clip id');
        if (!recordingStore) return { ok: false, id, removed: false, reason: 'unavailable' };
        const clip = await recordingStore.clipById(id);
        if (!clip) return { ok: false, id, removed: false, reason: 'not-found' };
        const settings = await recordingStore.settings();
        const location = recordingAbsolutePath(settings.location, 'location');
        const filePath = resolveSafeRecordingPath(location, clip.relativePath, fs, { allowMissing: true });
        if (!filePath) return { ok: false, id, removed: false, reason: 'unsafe-path' };
        const handle = openSafeRecordingFile(filePath, fs);
        if (!handle) {
          try { fs.lstatSync(filePath); return { ok: false, id, removed: false, reason: 'unsafe-path' }; }
          catch (err) { return err?.code === 'ENOENT' ? { ok: false, id, removed: false, reason: 'not-found' } : { ok: false, id, removed: false, reason: 'delete-failed' }; }
        }
        try {
          const deletion = unlinkSafeRecordingFile(filePath, handle, fs);
          if (!deletion.ok) return { ok: false, id, removed: false, reason: deletion.reason };
        } finally {
          closeSafeRecordingFile(handle, fs);
        }
        const deleted = await recordingStore.deleteClip(id);
        return deleted
          ? { ok: true, id, removed: true, reason: null }
          : { ok: false, id, removed: false, reason: 'not-found' };
      },

      // Profiles (M2b-B). Every channel returns the full envelope
      // { profiles, settings } so the renderer can re-render from one
      // response. `settings` mirrors ProfileStore.loadSettings() (the
      // persisted ocOnBoot / activeProfileId - the startup-registration truth lives in
          // startup-get). Payloads are validated before touching the store.
      'profiles-list': async (...args) => {
        assertNoPayload(args, 'profiles-list');
        return { profiles: await store.loadProfiles(), settings: await store.loadSettings() };
      },

      'profiles-export': async (...args) => {
        assertNoPayload(args, 'profiles-export');
        const [profiles, settings, recordingSettings, devices] = await Promise.all([
          store.loadProfiles(),
          store.loadSettings(),
          recordingStore?.settings?.() ?? {},
          backend.listDevices(),
        ]);
        return createProfileTransferEnvelope({ appVersion: PKG_VERSION, profiles, settings, recordingSettings, devices });
      },

      'profiles-import': async (payload) => {
        return serializeGameProfileMutation(async () => {
        const existing = await store.loadProfiles();
        const currentSettings = await store.loadSettings();
        const devices = await backend.listDevices();
        const plan = planProfileTransferImport({
          incoming: payload, existing, devices, currentSettings,
          // Persist-only settings: the same marker strip + full validator as
          // profiles-save. A profile whose settings fail is rejected and
          // reported by the planner, never written.
          sanitizeProfileSettings: sanitizeProfileSettingsForPersist,
        });
        const recordingSettings = recordingStore?.settings ? await recordingStore.settings() : null;
        try {
          await store.saveProfiles(plan.profiles);
          await store.saveSettings(
            { ...plan.settings, deviceId: currentSettings.deviceId, deviceKey: currentSettings.deviceKey },
            [currentSettings.activeProfileIds ?? {}, currentSettings.activeProfileId ?? null],
          );
          if (recordingStore?.saveSettings && Object.keys(plan.envelope.recording).length > 0) await recordingStore.saveSettings({ ...recordingSettings, ...plan.envelope.recording });
        } catch (error) {
          // Profile/settings/recording are separate sidecars. Roll back every
          // write if a later sidecar rejects so a failed import is atomic from
          // the renderer's perspective.
          try { await store.saveProfiles(existing); } catch { /* best effort */ }
          try {
            // Use the import's intended map and scalar as the rollback
            // baseline. A newer tray activation must remain a foreign change,
            // not be mistaken for part of the import we are compensating.
            await store.saveSettings(currentSettings, [plan.settings.activeProfileIds ?? {}, plan.settings.activeProfileId ?? null]);
          } catch { /* best effort */ }
          if (recordingStore?.saveSettings && recordingSettings) {
            try { await recordingStore.saveSettings(recordingSettings); } catch { /* best effort */ }
          }
          throw error;
        }
        return {
          profiles: await store.loadProfiles(),
          settings: await store.loadSettings(),
          applied: plan.applied,
          skipped: plan.skipped,
          orphaned: plan.orphaned,
          identityWarnings: plan.identityWarnings,
          imported: plan.applied.length,
        };
        });
      },

      'driver-monitor-status': async (...args) => {
        assertNoPayload(args, 'driver-monitor-status');
        return driverMonitor?.status?.() ?? { schemaVersion: 1, observations: {}, transitions: {} };
      },

      'driver-monitor-check': async (...args) => {
        assertNoPayload(args, 'driver-monitor-check');
        if (!driverMonitor?.observe) return { schemaVersion: 1, observations: {}, transitions: {}, changes: [] };
        const [devices, info] = await Promise.all([backend.listDevices(), driverInfo.get()]);
        return driverMonitor.observe(devices, { driverDate: info?.driverDate ?? null });
      },

      // M55a: scan is read-only. The adapter combines installed metadata and
      // running-process fallback; the catalog sidecar keeps non-running games.
      'games-scan': async (...args) => {
        assertNoPayload(args, 'games-scan');
        const result = await gameScan.scan();
        // The scan is the only path that labels rows as games. Keep the
        // conservative game gate here so Windows services and helper apps
        // never enter the persisted Game Profile catalog.
        const apps = normalizeScannedApps(result?.apps ?? [], [], { onlyGames: gameScan.onlyGames === true });
        let catalog = null;
        let sidecarError;
        try { catalog = await gameProfiles.syncCatalog(apps, { authoritative: true }); }
        catch (err) { sidecarError = `Game catalog unavailable: ${err instanceof Error ? err.message : String(err)}`; }
        return { ...(result ?? {}), apps, ...(catalog ? { catalog } : {}), ...(sidecarError ? { sidecarError } : {}) };
      },

      'game-catalog-list': async (...args) => {
        assertNoPayload(args, 'game-catalog-list');
        try { return await gameProfiles.loadCatalog(); }
        catch (err) { throw new Error(`game-catalog-list: ${err instanceof Error ? err.message : String(err)}`); }
      },

      'game-session-list': async (...args) => {
        assertNoPayload(args, 'game-session-list');
        const sessions = await readGameSessions(store?.dir);
        return sessions.sort((left, right) => right.endMs - left.endMs
          || (left.id < right.id ? -1 : left.id > right.id ? 1 : 0));
      },

      'game-session-latest': async (...args) => {
        assertNoPayload(args, 'game-session-latest');
        const latest = {};
        for (const session of await readGameSessions(store?.dir)) {
          const previous = latest[session.catalogPath];
          if (!previous || session.endMs >= previous.endMs) latest[session.catalogPath] = session;
        }
        return latest;
      },

      'game-catalog-add': async (...args) => {
        assertNoPayload(args, 'game-catalog-add');
        const selected = await chooseGameExecutable();
        const pickedPath = typeof selected === 'string'
          ? selected
          : selected && selected.canceled !== true && Array.isArray(selected.filePaths)
            ? selected.filePaths[0]
            : null;
        if (pickedPath && !validateSafeGameCandidate(pickedPath, { requireExists: true })) {
          throw new Error('game-catalog-add: selected executable is not a safe existing game candidate');
        }
        const safePath = validateSafeGameCandidate(pickedPath, { requireExists: true });
        if (!safePath) return { canceled: true, ...(await gameProfiles.loadCatalog()) };
        const base = path.win32.basename(safePath);
        const entry = {
          exePath: safePath,
          processName: base,
          displayName: base.replace(/\.exe$/i, ''),
          source: 'manual',
        };
        try {
          const media = await gameArtwork(safePath);
          // Keep compatibility with injected/test providers that return the
          // legacy icon string, while the real provider supplies separate
          // cached banner and icon values.
          if (typeof media === 'string' && media.length > 0) entry.artwork = media;
          else if (media && typeof media === 'object') {
            if (typeof media.artwork === 'string' && media.artwork.length > 0) entry.artwork = media.artwork;
            if (typeof media.banner === 'string' && media.banner.length > 0) entry.banner = media.banner;
          }
        } catch { /* artwork is optional; the renderer uses its deterministic fallback */ }
        try { return { canceled: false, ...(await gameProfiles.addCatalogEntry(entry)) }; }
        catch (err) { throw new Error(`game-catalog-add: ${err instanceof Error ? err.message : String(err)}`); }
      },

      'game-profile-capabilities': async (...args) => {
        if (args.length > 2) throw new Error('game-profile-capabilities takes a device id and optional executable path');
        const [deviceId, exePath] = args;
        assertValidDeviceId(deviceId);
        const safeExePath = exePath === undefined || exePath === null ? undefined : canonicalExePath(exePath);
        if (exePath !== undefined && exePath !== null && !safeExePath) {
          throw new Error('game-profile-capabilities: exePath must be an absolute Windows executable path');
        }
        if (typeof backend.getGameProfileCapabilities !== 'function') {
          return { enduranceGaming: false, xeFg: false, xeFgOptions: [], reason: 'Game Profile driver capabilities are unavailable.', xeFgReason: 'Game Profile driver capabilities are unavailable.' };
        }
        return backend.getGameProfileCapabilities(deviceId, safeExePath);
      },

      'game-catalog-sync': async (payload) => {
        if (!Array.isArray(payload)) throw new Error('game-catalog-sync: payload must be an array');
        for (const row of payload) {
          if (!validateSafeGameCandidate(row?.exePath ?? row?.ExecutablePath)) {
            throw new Error('game-catalog-sync: executable is not a safe existing game candidate');
          }
        }
        return { catalog: await gameProfiles.syncCatalog(normalizeScannedApps(payload, [], { onlyGames: true, requireExists: true }), { authoritative: true }) };
      },

      'game-settings-save': async (payload) => serializeGameProfileMutation(async () => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('game-settings-save: payload must be an object');
        if (Object.prototype.hasOwnProperty.call(payload, 'graphics')) {
          if (!payload.graphics || typeof payload.graphics !== 'object' || Array.isArray(payload.graphics)) throw new Error('game-settings-save: graphics must be an object');
          for (const [key, value] of Object.entries(payload.graphics)) {
            if (key === 'sharpening') {
              if (typeof value !== 'object' || value === null || Array.isArray(value)
                || Object.keys(value).some((nestedKey) => nestedKey !== 'enabled' && nestedKey !== 'percentage')
                || typeof value.enabled !== 'boolean' || !Number.isInteger(value.percentage) || value.percentage < 0 || value.percentage > 100) {
                throw new Error('game-settings-save: sharpening must be { enabled: boolean, percentage: integer 0-100 }');
              }
            }
          }
        }
        if (Object.prototype.hasOwnProperty.call(payload, 'gpuProfiles')) throw new Error('game-settings-save: save one GPU assignment at a time');
        if (payload.deviceKey !== undefined && payload.deviceKey !== null
          && (typeof payload.deviceKey !== 'string' || payload.deviceKey.trim().length === 0 || payload.deviceKey.length > 256)) {
          throw new Error('game-settings-save: deviceKey must be a non-empty stable GPU key or null');
        }
        if (payload.deviceName !== undefined && payload.deviceName !== null
          && (typeof payload.deviceName !== 'string' || payload.deviceName.trim().length === 0 || payload.deviceName.length > 256)) {
          throw new Error('game-settings-save: deviceName must be a non-empty GPU name or null');
        }
        const clean = normalizeGameSettings(payload);
        if (!clean) throw new Error('game-settings-save: exePath must be an absolute Windows path');
        const safePath = validateSafeGameCandidate(clean.exePath);
        if (!safePath) throw new Error('game-settings-save: executable is not a safe existing game candidate');
        const catalog = await gameProfiles.loadCatalog();
        if (!catalog?.catalog?.some((entry) => entry.exePath === safePath)) {
          throw new Error('game-settings-save: executable is not present in the game catalog');
        }
        const targetKey = payload.deviceKey === undefined || payload.deviceKey === null ? null : payload.deviceKey.trim();
        const persisted = await store.loadSettings();
        const previous = catalog.settings?.find((item) => item.exePath === safePath) ?? null;
        const previousAssignment = previous?.gpuProfiles?.find((item) => (item.deviceKey ?? null) === targetKey) ?? null;
        const assignment = mergeGameGpuProfilePatch(previousAssignment, {
          ...payload,
          deviceKey: targetKey,
          graphics: clean.graphics,
        });
        const target = await gameProfileTarget(targetKey, persisted);
        const targetDeviceId = Number.isInteger(target?.id) ? target.id : null;
        if (assignment.tuningProfileId !== null) {
          const profiles = await store.loadProfiles();
          const selectedProfile = profiles.find((profile) => profile.id === assignment.tuningProfileId);
          if (!selectedProfile) {
            throw new Error('game-settings-save: tuning profile was not found');
          }
          const profileTargetsDevice = !selectedProfile.deviceKey
            || selectedProfile.deviceKey === targetKey
            || selectedProfile.deviceKey === target?.deviceKey
            || (Array.isArray(target?.deviceKeys) && target.deviceKeys.includes(selectedProfile.deviceKey));
          if (!profileTargetsDevice) {
            throw new Error('game-settings-save: tuning profile belongs to another GPU');
          }
        }
        let graphics = assignment.graphics;
        let xeFgRefusal = null;
        if (Object.prototype.hasOwnProperty.call(graphics, 'frameGenOverride')) {
          let capabilities = null;
          if (targetDeviceId !== null && typeof backend.getGameProfileCapabilities === 'function') {
            try { capabilities = await backend.getGameProfileCapabilities(targetDeviceId, safePath); } catch { /* fail closed below */ }
          }
          if (capabilities?.xeFg !== true) {
            const { frameGenOverride: _ignored, ...withoutXeFg } = graphics;
            graphics = withoutXeFg;
            if (assignment.enabled === true) {
              xeFgRefusal = {
                ok: false,
                errorCode: 'unsupported',
                message: capabilities?.xeFgReason ?? 'XeFG is unavailable for this executable.',
              };
            }
          }
        }
        // Never persist an XeFG override for an executable that the capability
        // gate did not prove eligible. This also cleans stale values from an
        // older sidecar when a profile is edited after the gate is tightened.
        const finalAssignment = normalizeGameGpuProfile({ ...assignment, graphics });
        const rtssFrameLimit = graphics.frameLimit && typeof graphics.frameLimit === 'object'
          ? { ...graphics.frameLimit, enabled: assignment.enabled === true && graphics.frameLimit.enabled === true }
          : null;
        const previousFrameLimitWasEnabled = previousAssignment?.graphics?.frameLimit?.enabled === true;
        const rtssApply = rtssFrameLimit
          ? await applyRtssFrameLimit(rtssFrameLimit, safePath, previousFrameLimitWasEnabled && rtssFrameLimit.enabled !== true)
          : null;
        if (rtssApply?.result?.cleanupPending === true) {
          const cleanupMessage = rtssApply.result.cleanupError ?? rtssApply.result.error ?? 'RTSS cleanup could not be verified';
          return {
            settings: previous,
            apply: {
              ok: false,
              cleanupPending: true,
              perControl: {
                ...(rtssApply.perControl ?? {}),
                frameLimit: { ok: false, errorCode: 'cleanup-pending', message: cleanupMessage },
                ...(xeFgRefusal ? { frameGenOverride: xeFgRefusal } : {}),
              },
              message: `RTSS frame-limit cleanup failed: ${cleanupMessage}`,
            },
          };
        }
        let graphicsForDriver = graphics;
        if (rtssApply?.handled === true) {
          const { frameLimit: _rtssFrameLimit, ...withoutFrameLimit } = graphicsForDriver;
          graphicsForDriver = withoutFrameLimit;
        }
        const rollbackRtss = async () => {
          if (rtssApply?.handled !== true) return { ok: true };
          const previousFrameLimit = previousAssignment?.graphics?.frameLimit;
          const restorePreviousLimiter = previousFrameLimit?.enabled === true;
          if (restorePreviousLimiter) {
            // First restore the exact prior profile fields (including an
            // existing denominator), then re-enable the shared RTSS flag.
            // A single enabled write would preserve the cap value but could
            // silently normalize the denominator to 1.
            const profileRestore = await applyRtssFrameLimit(
              { enabled: false, value: previousFrameLimit.value },
              safePath,
              true,
              rtssApply.result?.rollbackToken ?? null,
            );
            const profileRestored = profileRestore?.handled === true
              && profileRestore.result?.ok === true
              && profileRestore.result?.used === true
              && profileRestore.result?.removed === true
              && (profileRestore.result?.flagRestored === true || profileRestore.result?.flagRestorationDeferred === true);
            if (!profileRestored) return { ok: false, error: profileRestore?.result?.error ?? 'RTSS profile rollback was not applied' };
            const limiterRestored = await applyRtssFrameLimit(
              { enabled: true, value: previousFrameLimit.value },
              safePath,
              false,
              rtssApply.result?.rollbackToken ?? null,
            );
            return limiterRestored?.handled === true
              && limiterRestored.result?.ok === true
              && limiterRestored.result?.used === true
              && limiterRestored.result?.enabled === true
              ? { ok: true }
              : { ok: false, error: limiterRestored?.result?.error ?? 'RTSS limiter re-enable was not applied' };
          }
          const rollback = await applyRtssFrameLimit(
            { enabled: false, value: previousFrameLimit?.value ?? rtssFrameLimit?.value },
            safePath,
            true,
            rtssApply.result?.rollbackToken ?? null,
          );
          return rollback?.handled === true
            && rollback.result?.ok === true
            && rollback.result?.used === true
            && rollback.result?.removed === true
            && (rollback.result?.flagRestored === true || rollback.result?.flagRestorationDeferred === true)
            ? { ok: true }
            : { ok: false, error: rollback?.result?.error ?? 'RTSS rollback was not applied' };
        };
        // RTSS owns the frame-limit field when available, but the driver's
        // per-executable scope still needs to be disabled when the user turns
        // a previously enabled assignment off. An empty settings payload is
        // meaningful here: it removes the old native override instead of
        // leaving the IGCL fallback active behind the RTSS profile.
        const resetDriverScope = assignment.enabled !== true;
        let apply;
        let nativeApplyAttempted = false;
        const requiresNativeApply = Object.keys(graphicsForDriver).length > 0 || resetDriverScope;
        const rollbackNative = async () => {
          if (!nativeApplyAttempted) return { ok: true };
          const previousGraphics = { ...(previousAssignment?.graphics ?? {}) };
          if (rtssApply?.handled === true) delete previousGraphics.frameLimit;
          try {
            const rollback = await applyGameProfileDriverScope({
              target,
              exePath: safePath,
              settings: previousGraphics,
              enabled: previousAssignment?.enabled === true,
            });
            return rollback?.ok === true
              ? { ok: true }
              : { ok: false, error: rollback?.message ?? rollback?.errorCode ?? 'native rollback was not applied' };
          } catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
          }
        };
        if (!requiresNativeApply) {
          const perControl = {
            ...(rtssApply?.handled === true ? rtssApply.perControl : {}),
            ...(xeFgRefusal ? { frameGenOverride: xeFgRefusal } : {}),
          };
          apply = {
            ok: xeFgRefusal ? false : true,
            perControl,
          };
        } else if (targetDeviceId === null || (!applyRunner?.gameProfileApplyIsolated && typeof backend.setGameProfileSettings !== 'function')) {
          const unsupported = Object.fromEntries(Object.keys(graphicsForDriver).map((key) => [key, {
            ok: false,
            errorCode: 'unsupported',
            message: 'the selected graphics adapter cannot apply per-game driver settings',
          }]));
          apply = {
            ok: false,
            skipped: true,
            perControl: {
              ...unsupported,
              ...(rtssApply?.handled === true ? rtssApply.perControl : {}),
              ...(xeFgRefusal ? { frameGenOverride: xeFgRefusal } : {}),
            },
            message: 'the selected graphics adapter cannot apply all per-game driver settings',
          };
        } else {
          // Always update the driver scope. Disabling Use Profile must
          // restore this executable to the global graphics settings.
          nativeApplyAttempted = true;
          apply = await applyGameProfileDriverScope({
            target,
            exePath: safePath,
            settings: graphicsForDriver,
            enabled: assignment.enabled === true,
          });
          if (apply?.ok === true) {
            if (rtssApply?.handled === true) {
              apply = { ...apply, perControl: { ...(apply?.perControl ?? {}), ...rtssApply.perControl } };
            }
            if (xeFgRefusal) {
              apply = {
                ...apply,
                ok: false,
                perControl: { ...(apply?.perControl ?? {}), frameGenOverride: xeFgRefusal },
              };
            }
          } else if (rtssApply?.handled === true) {
            apply = { ...apply, perControl: { ...(apply?.perControl ?? {}), ...rtssApply.perControl } };
          }
        }
        if (apply?.ok !== true) {
          const nativeRollback = await rollbackNative();
          const rollback = await rollbackRtss();
          if (nativeRollback.ok !== true || rollback.ok !== true) {
            const cleanupErrors = [nativeRollback, rollback]
              .filter((item) => item.ok !== true)
              .map((item) => item.error)
              .filter(Boolean)
              .join(' ');
            apply = {
              ...apply,
              cleanupPending: true,
              message: `${apply.message ?? 'per-game settings apply failed'} ${cleanupErrors || 'runtime cleanup was not applied'}.`,
            };
          }
        }
        if (apply?.ok !== true) return { settings: previous, apply };
        let saved;
        try {
          saved = await gameProfiles.saveSettings({
            ...previous,
            exePath: safePath,
            gpuProfiles: mergeGameGpuProfiles(previous?.gpuProfiles, [finalAssignment]),
          });
        } catch (err) {
          const nativeRollback = await rollbackNative();
          const rtssRollback = await rollbackRtss();
          const rollbackMessage = nativeRollback.ok && rtssRollback.ok
            ? 'Runtime changes were rolled back.'
            : 'Runtime cleanup is still pending.';
          throw new Error(`game-settings-save: profile persistence failed (${err instanceof Error ? err.message : String(err)}). ${rollbackMessage}`);
        }
        return { settings: saved, apply };
      }),

      'game-settings-delete': async (payload) => serializeGameProfileMutation(async () => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('game-settings-delete: payload must be an object');
        const exePath = canonicalExePath(payload.exePath);
        if (!exePath) throw new Error('game-settings-delete: exePath must be an absolute Windows path');
        const catalog = await gameProfiles.loadCatalog();
        const existing = catalog?.settings?.find((item) => item.exePath === exePath) ?? null;
        const assignments = Array.isArray(existing?.gpuProfiles) ? existing.gpuProfiles : [];
        const persisted = await store.loadSettings();
        const clearedTargets = new Set();
        const attemptedNativeCleanup = [];
        let rtssCleanup = null;
        const compensateNativeCleanup = async () => {
          const errors = [];
          for (const entry of attemptedNativeCleanup.slice().reverse()) {
            try {
              const rollback = await applyGameProfileDriverScope({
                target: entry.target,
                exePath,
                settings: { ...(entry.assignment?.graphics ?? {}) },
                enabled: entry.assignment?.enabled === true,
              });
              if (rollback?.ok !== true) errors.push(`${entry.target.deviceKey ?? entry.target.id}: ${rollback?.message ?? rollback?.errorCode ?? 'native rollback failed'}`);
            } catch (error) {
              errors.push(`${entry.target.deviceKey ?? entry.target.id}: ${error instanceof Error ? error.message : String(error)}`);
            }
          }
          return errors.length > 0 ? { ok: false, error: errors.join('; ') } : { ok: true };
        };
        const failDeleteWithCompensation = async (message) => {
          const compensation = await compensateNativeCleanup();
          throw new Error(compensation.ok ? message : `${message} Runtime cleanup is still pending: ${compensation.error}`);
        };
        const compensateRtssCleanup = async () => {
          if (!(rtssCleanup?.ok === true && rtssCleanup?.used === true)) return { ok: true };
          const frameLimitAssignment = assignments.find((assignment) => assignment?.graphics?.frameLimit?.enabled === true);
          if (!frameLimitAssignment) return { ok: true };
          try {
            const restored = await rtssFrameLimiter.applyFrameLimit({
              enabled: true,
              value: frameLimitAssignment.graphics.frameLimit.value,
              executablePath: exePath,
            });
            return restored?.ok === true && restored?.used === true
              ? { ok: true }
              : { ok: false, error: restored?.error ?? 'RTSS runtime restoration was not verified' };
          } catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : String(error) };
          }
        };
        for (const assignment of assignments) {
          const targetKey = typeof assignment?.deviceKey === 'string' && assignment.deviceKey.length > 0
            ? assignment.deviceKey
            : null;
          const target = await gameProfileTarget(targetKey, persisted);
          const targetIdentity = target?.deviceKey ?? (Number.isInteger(target?.id) ? `id:${target.id}` : null);
          if (!target || !targetIdentity) {
            await failDeleteWithCompensation(`game-settings-delete: cannot resolve the configured GPU for ${targetKey ?? 'the legacy assignment'}`);
          }
          if (clearedTargets.has(targetIdentity)) continue;
          const cleanupEntry = { target, assignment };
          attemptedNativeCleanup.push(cleanupEntry);
          const native = await applyGameProfileDriverScope({ target, exePath, settings: {}, enabled: false });
          if (native?.ok !== true) {
            await failDeleteWithCompensation(`game-settings-delete: native cleanup failed for ${target.deviceKey ?? target.id}: ${native?.message ?? native?.errorCode ?? 'unknown error'}`);
          }
          clearedTargets.add(targetIdentity);
        }
        const hadArcPowerFrameLimit = assignments.some((profile) => profile?.graphics?.frameLimit?.enabled === true);
        // Deleting a sidecar must not leave an Arc Power-owned RTSS app cap
        // behind for a profile the user can no longer edit.
        if (hadArcPowerFrameLimit) {
          rtssCleanup = typeof rtssFrameLimiter?.applyFrameLimit === 'function'
            ? await rtssFrameLimiter.applyFrameLimit({ enabled: false, executablePath: exePath, removeProfile: true })
            : null;
          if (!(rtssCleanup?.ok === true
            && rtssCleanup?.used === true
            && rtssCleanup?.removed === true
            && (rtssCleanup?.flagRestored === true || rtssCleanup?.flagRestorationDeferred === true))) {
            await failDeleteWithCompensation(`game-settings-delete: RTSS cleanup failed: ${rtssCleanup?.error ?? 'profile removal was not verified'}`);
          }
        }
        try {
          return await gameProfiles.deleteSettings(exePath);
        } catch (error) {
          const nativeRestore = await compensateNativeCleanup();
          const rtssRestore = await compensateRtssCleanup();
          let persistenceRestore = { ok: true };
          if (existing && typeof gameProfiles.saveSettings !== 'function') {
            persistenceRestore = { ok: false, error: 'sidecar restoration is unavailable' };
          } else if (existing) {
            try {
              await gameProfiles.saveSettings(existing);
            } catch (restoreError) {
              persistenceRestore = { ok: false, error: restoreError instanceof Error ? restoreError.message : String(restoreError) };
            }
          }
          const details = [nativeRestore, rtssRestore, persistenceRestore]
            .filter((item) => item.ok !== true)
            .map((item) => item.error)
            .filter(Boolean)
            .join('; ');
          throw new Error(`game-settings-delete: persistence failed (${error instanceof Error ? error.message : String(error)}). ${details || 'runtime and sidecar state were restored.'}`);
        }
      }),

      'game-profiles-list': async (...args) => {
        assertNoPayload(args, 'game-profiles-list');
        const profiles = await store.loadProfiles();
        return { associations: await gameProfiles.load(new Set(profiles.map((p) => p.id))) };
      },

      'game-profile-save': async (payload) => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('game-profile-save: payload must be an object');
        return serializeGameProfileMutation(async () => {
          const profiles = await store.loadProfiles();
          const profile = profiles.find((p) => p.id === payload.profileId);
          if (!profile) throw new Error('game-profile-save: profile not found');
          const exePath = canonicalExePath(payload.exePath);
          if (!exePath) throw new Error('game-profile-save: exePath must be an absolute Windows path');
          const clean = normalizeAssociation({ ...payload, exePath, profileId: profile.id });
          if (!clean) throw new Error('game-profile-save: invalid association');
          return { associations: await gameProfiles.upsert(clean, new Set(profiles.map((p) => p.id))) };
        });
      },

      'game-profile-delete': async (payload) => {
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('game-profile-delete: payload must be an object');
        return serializeGameProfileMutation(async () => {
          const profiles = await store.loadProfiles();
          if (!profiles.some((p) => p.id === payload.profileId)) throw new Error('game-profile-delete: profile not found');
          return { associations: await gameProfiles.delete(payload.profileId, payload.exePath, new Set(profiles.map((p) => p.id))) };
        });
      },

      'profiles-save': async (profile) => {
        return serializeGameProfileMutation(async () => {
        if (typeof profile !== 'object' || profile === null || Array.isArray(profile)) {
          throw new Error('profiles-save: profile must be an object');
        }
        if (typeof profile.id !== 'string' || profile.id.length === 0) {
          throw new Error('profiles-save: id must be a non-empty string');
        }
        // M2b review F6: profile ids still share the startup-set intent -
        // whitespace would silently break the startup-get round trip.
        if (!/^\S+$/u.test(profile.id)) {
          throw new Error('profiles-save: id must not contain whitespace');
        }
        if (profile.id.length > MAX_PROFILE_ID_LENGTH || !isValidProfileId(profile.id)) {
          throw new Error(`profiles-save: id must not exceed ${MAX_PROFILE_ID_LENGTH} UTF-16 code units`);
        }
        const name = normalizeProfileName(profile.name);
        if (name === null) {
          throw new Error('profiles-save: name must be a non-empty string');
        }
        if (typeof profile.ocOnBoot !== 'boolean') {
          throw new Error('profiles-save: ocOnBoot must be a boolean');
        }
        // Session/restore metadata is never persisted: a saved profile
        // can never carry a manual mode flag or the restore marker into
        // a later profile apply (which would bypass bracket safety).
        const settings = sanitizeProfileSettingsForPersist(profile.settings ?? {});
        const existing = (await store.loadProfiles()).find((p) => p.id === profile.id);
        await store.saveProfile({
          id: profile.id,
          name,
          createdAt: existing?.createdAt ?? (typeof profile.createdAt === 'string' ? profile.createdAt : new Date().toISOString()),
          settings,
          ocOnBoot: profile.ocOnBoot,
          ...(profile.deviceKey !== undefined ? { deviceKey: profile.deviceKey } : {}),
          ...(profile.deviceName !== undefined ? { deviceName: profile.deviceName } : {}),
        });
        return { profiles: await store.loadProfiles(), settings: await store.loadSettings() };
        });
      },

      // Update-only, snapshot-checked mutation for the direct tuning editor.
      // The store performs the compare and update in one critical operation;
      // this handler never loads/applies hardware settings or changes mappings.
      'profiles-update-settings': async (request) => serializeGameProfileMutation(async () => {
        if (typeof request !== 'object' || request === null || Array.isArray(request)) {
          throw new Error('profiles-update-settings: request must be an object');
        }
        if (typeof request.id !== 'string' || request.id.length === 0 || !isValidProfileId(request.id)) {
          throw new Error('profiles-update-settings: id must be a valid non-empty string');
        }
        if (typeof request.deviceKey !== 'string' || request.deviceKey.trim().length === 0) {
          throw new Error('profiles-update-settings: deviceKey must be a non-empty string');
        }
        if (typeof request.expectedProfile !== 'object' || request.expectedProfile === null || Array.isArray(request.expectedProfile)) {
          throw new Error('profiles-update-settings: expectedProfile must be the opened profile snapshot');
        }
        if (request.expectedProfile.id !== request.id
          || request.expectedProfile.deviceKey !== request.deviceKey) {
          return { status: 'conflict', reason: 'owner-mismatch' };
        }
        // VF data is hidden in this editor. Never accept it from the client:
        // the store retains the current row's exact values after its stale check.
        const vfKeys = ['vfCurve', 'vfCurveResetToDefault', 'vfCurveProfileStock', 'vfCurveBaseline', 'vfCurveStockReference', 'vfCurveAdaptiveNormalization', 'vfCurveStrictNormalization', 'vfCurveRestoreWrite', 'vfCurveSearchAdmission', 'vfCurveAutoTuned'];
        const rawSettings = request.settings;
        if (!rawSettings || typeof rawSettings !== 'object' || Array.isArray(rawSettings)) {
          throw new Error('apply-settings payload must be a plain object');
        }
        const settings = sanitizeProfileSettingsForPersist(Object.fromEntries(Object.entries(rawSettings).filter(([key]) => !vfKeys.includes(key))));
        const previous = request.expectedProfile.settings ?? {};
        const stockKeys = ['gpuVoltOffsetV', 'gpuFreqOffsetMhz'];
        const offsetsUnchanged = stockKeys.every((key) => Object.hasOwn(settings, key) === Object.hasOwn(previous, key)
          && isDeepStrictEqual(settings[key], previous[key]));
        if (previous.vfCurveProfileStock === true && !offsetsUnchanged
          && stockKeys.some((key) => typeof settings[key] === 'number' && settings[key] !== 0)) {
          throw new Error('vfCurveProfileStock cannot be combined with nonzero core offsets');
        }
        validateProfileUpdateFanTuple(settings, previous);
        const updated = await store.updateProfileSettingsIfUnchanged({
          id: request.id,
          deviceKey: request.deviceKey,
          expectedProfile: request.expectedProfile,
          settings,
        });
        if (updated.status !== 'updated') return updated;
        return {
          status: 'updated',
          profiles: await store.loadProfiles(),
          settings: await store.loadSettings(),
        };
      }),

      'profiles-delete': async (id) => {
        if (typeof id !== 'string' || id.length === 0) {
          throw new Error('profiles-delete: id must be a non-empty string');
        }
        return serializeGameProfileMutation(async () => {
          await store.deleteProfile(id);
          const settings = await store.loadSettings();
          const activeMap = settings.activeProfileIds && typeof settings.activeProfileIds === 'object'
            ? Object.fromEntries(Object.entries(settings.activeProfileIds).filter(([, profileId]) => profileId !== id))
            : undefined;
          if (activeMap !== undefined || settings.activeProfileId === id) {
            await store.saveSettings({
              ...settings,
              activeProfileIds: activeMap ?? {},
              activeProfileId: settings.activeProfileId === id ? null : settings.activeProfileId,
            }, [settings.activeProfileIds ?? {}, settings.activeProfileId ?? null]);
          }
          const remaining = await store.loadProfiles();
          // The optional sidecar is best-effort cleanup.  A corrupt/future
          // sidecar must not make the legacy profile delete action fail.
          try { await gameProfiles.cleanupProfile(id, new Set(remaining.map((p) => p.id))); } catch { /* surfaced by game-profiles-list */ }
          return { profiles: await store.loadProfiles(), settings: await store.loadSettings() };
        });
      },

      'profiles-rename': async (id, name) => {
        return serializeGameProfileMutation(async () => {
        if (typeof id !== 'string' || id.length === 0) {
          throw new Error('profiles-rename: id must be a non-empty string');
        }
        if (typeof name !== 'string' || name.trim().length === 0) {
          throw new Error('profiles-rename: name must be a non-empty string');
        }
        const profiles = await store.loadProfiles();
        const profile = profiles.find((p) => p.id === id);
        if (!profile) throw new Error(`profiles-rename: profile '${id}' not found`);
        await store.saveProfile({ ...profile, name: name.trim() });
        return { profiles: await store.loadProfiles(), settings: await store.loadSettings() };
        });
      },

      // Compatibility-host parity for the native snapshot activation. Native
      // shipped builds own this channel outright; the Electron/mock host must
      // still commit it so the differential harness exercises the same
      // per-GPU map entry + legacy scalar write instead of a refusal. The
      // native mock-mode refusal deliberately does not apply here: this host
      // IS the compatibility host. The write goes through the existing
      // profiles-settings-save envelope so there is exactly one notion of
      // "active" and one settings store path. A legacy alias activation also
      // rebinds the stored row to the canonical key (with rollback) because the
      // store's resolver requires the row key and map key to be identical.
      'profiles-activate-snapshot': async (...args) => serializeGameProfileMutation(async () => {
        if (args.length !== 3) throw new Error('profiles-activate-snapshot expects snapshot, device id and key');
        const [snapshot, deviceId, deviceKey] = args;
        if (!Number.isInteger(deviceId) || deviceId < 0) throw new Error('invalid device id');
        if (typeof deviceKey !== 'string') throw new Error('invalid device key');
        const snapshotKey = snapshot && typeof snapshot === 'object' ? snapshot.deviceKey : undefined;
        let inventory = [];
        try {
          inventory = await backend.listDevices();
        } catch {
          inventory = [];
        }
        // Mirror the native gate order: canonicalise the snapshot's STORED key
        // before refusing the mismatch. An alias-bound profile from an older
        // build is still this adapter's profile, and its canonical key is what
        // the renderer requested.
        const boundKey = canonicalSnapshotProfileKey(inventory, deviceId, deviceKey, snapshotKey);
        if (boundKey === null) {
          return { status: 'unsupported', committed: false, message: 'The profile snapshot targets a different GPU.' };
        }
        if (!exactCanonicalDeviceTarget(inventory, deviceId, deviceKey)) {
          return {
            status: 'unsupported',
            committed: false,
            message: 'The selected GPU identity could not be verified for profile activation.',
          };
        }
        if (!snapshot || typeof snapshot.id !== 'string' || !isValidProfileId(snapshot.id)) {
          return { status: 'conflict', committed: false, message: 'invalid profile snapshot' };
        }
        const normalizedKey = normalizeProfileGpuKey(deviceKey);
        if (!normalizedKey || normalizeProfileGpuKey(boundKey) !== normalizedKey) {
          return { status: 'conflict', committed: false, message: 'profile target is not exactly bound' };
        }
        // The snapshot is the full row the renderer applied. Re-prove it is
        // still the one stored row, matching the native lock-scoped check.
        const profiles = await store.loadProfiles();
        const matches = (Array.isArray(profiles) ? profiles : [])
          .filter((row) => row?.id === snapshot.id);
        if (matches.length !== 1 || !isDeepStrictEqual(matches[0], snapshot)) {
          return {
            status: 'conflict',
            committed: false,
            message: 'profile snapshot changed, was deleted, or has duplicate IDs',
          };
        }
        // The stored row still holds its old alias; re-prove it canonicalises
        // to this same adapter, exactly like the missing/foreign-row refusal.
        const storedCanonicalKey = canonicalSnapshotProfileKey(
          inventory, deviceId, deviceKey, matches[0].deviceKey,
        );
        if (storedCanonicalKey === null || normalizeProfileGpuKey(storedCanonicalKey) !== normalizedKey) {
          return {
            status: 'error',
            committed: false,
            message: `saved profile '${snapshot.id}' no longer targets GPU '${deviceKey}'`,
          };
        }
        // The persisted row must carry the SAME canonical key as the active
        // map: the store's active-profile resolver drops a map entry whose
        // profile row key differs (active_profile_entries), and the legacy
        // scalar fallback would then re-add the profile under the alias. Mirror
        // the native canonicalisation by rebinding the row, but only after the
        // snapshot above is proven current, so a conflict mutates nothing.
        const rewriteNeeded = matches[0].deviceKey !== deviceKey;
        const restoreRows = async () => {
          if (!rewriteNeeded) return true;
          try { await store.saveProfiles(profiles); return true; }
          catch { return false; }
        };
        if (rewriteNeeded) {
          try {
            await store.saveProfiles(profiles.map((row) => (
              row?.id === snapshot.id ? { ...matches[0], deviceKey } : row
            )));
          } catch (error) {
            return {
              status: 'error', committed: false,
              message: error instanceof Error ? error.message : String(error),
            };
          }
        }
        const settingsCommitProven = async () => {
          const after = await store.loadSettings();
          return after?.activeProfileId === snapshot.id
            && normalizeActiveProfileIds(after?.activeProfileIds)[normalizedKey] === snapshot.id;
        };
        // Mirror native active_profile_settings_patch: retain every other
        // valid GPU mapping and set both keys for this adapter.
        const current = await store.loadSettings();
        const activeProfileIds = {
          ...normalizeActiveProfileIds(current?.activeProfileIds),
          [normalizedKey]: snapshot.id,
        };
        try {
          const saved = await handlers['profiles-settings-save']({ activeProfileIds, activeProfileId: snapshot.id });
          const committed = saved?.activeProfileId === snapshot.id
            && normalizeActiveProfileIds(saved?.activeProfileIds)[normalizedKey] === snapshot.id;
          if (committed) return { status: 'success', committed: true };
          // The handler answered without proving the write; prove it from the
          // store before deciding the row rewrite has to be undone.
          let proven = false;
          try { proven = await settingsCommitProven(); } catch { /* unreadable store cannot prove a commit */ }
          if (proven) return { status: 'success', committed: true };
          const restored = await restoreRows();
          return {
            status: 'error', committed: false,
            message: restored
              ? 'profile activation did not persist'
              : 'profile activation did not persist, and the saved profile could not be rebound to its alias',
          };
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          // A packaged registration failure is reported AFTER the settings
          // commit; prove the write instead of guessing from the throw. A
          // committed activation keeps the canonical row: the profile IS
          // active, and the map key matches it.
          let committed = false;
          try { committed = await settingsCommitProven(); } catch { /* unreadable store cannot prove a commit */ }
          if (committed) return { status: 'error', committed, message };
          const restored = await restoreRows();
          return {
            status: 'error', committed: false,
            message: restored
              ? message
              : `${message}; the saved profile could not be rebound to its alias`,
          };
        }
      }),

      // Persisted-settings patch (activeProfileId / ocOnBoot + M4-D the
      // Settings-tab fields). Read-modify-write in main so the renderer can
      // never clobber waiverAccepted. M4-D2 (plan F4 / review F1): THIS
      // handler is the ONLY writer of the startup registration (via the
      // startup adapter) - every settings save re-derives it from the MERGED
      // intent (startWithWindows || (ocOnBoot && an active profile)), so a
      // missing/externally-deleted value self-heals on the next save.
      // One registration write per save; a legacy Run failure degrades to the
      // honest save envelope (the intent still persists and the renderer's
      // mismatch hint surfaces the disagreement until the next save
      // re-derives). The value write lands BEFORE the settings save: a
      // partial failure (save threw) leaves the registration ahead of the
      // intent - the renderer's catch re-queries startup-get and the
      // mismatch hint explains the disagreement honestly.
      'profiles-settings-save': async (patch) => {
        const save = async () => {
        if (typeof patch !== 'object' || patch === null || Array.isArray(patch)) {
          throw new Error('profiles-settings-save: patch must be an object');
        }
        const cur = await store.loadSettings();
        const monitorLogDir = normalizeMonitorLogDir(patch.monitorLogDir) ?? normalizeMonitorLogDir(cur.monitorLogDir);
        const next = {
          waiverAccepted: cur.waiverAccepted,
          ocOnBoot: patch.ocOnBoot === undefined ? cur.ocOnBoot : patch.ocOnBoot === true,
          activeProfileId: patch.activeProfileId === undefined
            ? cur.activeProfileId
            : (typeof patch.activeProfileId === 'string' && patch.activeProfileId.length > 0 ? patch.activeProfileId : null),
          ...(patch.activeProfileIds !== undefined || cur.activeProfileIds !== undefined
            ? {
                activeProfileIds: patch.activeProfileIds === undefined
                  ? cur.activeProfileIds
                  : (patch.activeProfileIds && typeof patch.activeProfileIds === 'object' && !Array.isArray(patch.activeProfileIds)
                    ? patch.activeProfileIds
                    : {}),
              }
            : {}),
          // M3-C-E: the OC mode is never touched by the profiles patch.
          ocMode: cur.ocMode,
          // M157: preserve each physical GPU's tuning mode through this
          // unrelated read-modify-write channel.
          ...(cur.ocModes !== undefined ? { ocModes: cur.ocModes } : {}),
          // M4-B: the once-only Advanced-mode warning acceptance is never
          // touched by the profiles patch either.
          advancedModeAccepted: cur.advancedModeAccepted,
          // M4-D: the Settings-tab fields (startWithWindows/startMinimized)
          // - the Settings page persists them through this channel (absent
          // -> keep the current value, same read-modify-write rule).
          startWithWindows: patch.startWithWindows === undefined
            ? cur.startWithWindows
            : patch.startWithWindows === true,
          // RTSS startup is a separate preference, but this channel is a
          // read-modify-write of the same settings file. Preserve it so an
          // unrelated Settings/Profiles save cannot erase the user's choice.
          ...(patch.rtssOnBoot !== undefined || cur.rtssOnBoot !== undefined
            ? {
                rtssOnBoot: patch.rtssOnBoot === undefined
                  ? cur.rtssOnBoot === true
                  : patch.rtssOnBoot === true,
              }
            : {}),
          ...(typeof patch.lastSeenChangelogVersion === 'string' || typeof cur.lastSeenChangelogVersion === 'string'
            ? {
                lastSeenChangelogVersion: typeof patch.lastSeenChangelogVersion === 'string'
                  ? patch.lastSeenChangelogVersion
                  : cur.lastSeenChangelogVersion,
              }
            : {}),
          startMinimized: patch.startMinimized === undefined
            ? cur.startMinimized
            : patch.startMinimized === true,
          closeToTray: patch.closeToTray === undefined
            ? cur.closeToTray
            : patch.closeToTray === true,
          arcSleep: normalizeArcSleepSettings(patch.arcSleep === undefined
            ? cur.arcSleep
            : { ...(cur.arcSleep ?? {}), ...(patch.arcSleep && typeof patch.arcSleep === 'object' ? patch.arcSleep : {}) }),
          // M4-D2: the Monitoring "Log to file" toggle (same rule).
          monitorLogToFile: patch.monitorLogToFile === undefined
            ? cur.monitorLogToFile
            : patch.monitorLogToFile === true,
          // Monitoring log field selection is independent of the on/off
          // switch. Keep the field additive for legacy settings envelopes;
          // an explicit [] is valid and means log no metrics.
          ...(patch.monitorLogMetrics !== undefined || cur.monitorLogMetrics !== undefined
            ? {
                monitorLogMetrics: patch.monitorLogMetrics === undefined
                  ? cur.monitorLogMetrics
                  : normalizeMonitorLogMetrics(patch.monitorLogMetrics),
              }
            : {}),
          ...(monitorLogDir !== undefined ? { monitorLogDir } : {}),
          // M4-F (S3): the persisted GPU selection is NEVER chosen by the
          // profiles patch - the envelope carries it read-modify-write so
          // a Settings/Profiles save can never clobber device-set's write
          // M29: preserve both session id and durable identity; the patch
          // never chooses or clobbers the selected GPU.
          deviceId: Number.isInteger(cur.deviceId) && cur.deviceId >= 0 ? cur.deviceId : null,
          deviceKey: typeof cur.deviceKey === 'string' && cur.deviceKey.length > 0 ? cur.deviceKey : null,
          // 1.0.1 Themes (M4): the persisted UI theme rides the envelope
          // read-modify-write like the rest. An INVALID patch.theme keeps
          // the CURRENT theme - never a silent reset to 'classic' (the
          // store fallback is 'classic' for absent fields on old files, but
          // a garbage patch must not blow away the user's choice).
          theme: patch.theme === undefined
            ? cur.theme
            : (THEMES.includes(patch.theme) ? patch.theme : cur.theme),
          // M5/M6: the software-overlay fields (the Overlay Settings page
          // persists them through this channel). The letter REJECTS with an
          // honest error when it is not exactly one letter (the rule:
          // CTRL + <letter> - the letter is the only changeable part); the
          // position REJECTS outside the four corners; the scale is CLAMPED
          // to the slider's 0.5..2.0 range (never rejected - the slider
          // cannot produce an out-of-range value).
          overlayEnabled: patch.overlayEnabled === undefined
            ? cur.overlayEnabled
            : patch.overlayEnabled === true,
          overlayHotkeyLetter: patch.overlayHotkeyLetter === undefined
            ? cur.overlayHotkeyLetter
            : validateOverlayHotkeyLetter(patch.overlayHotkeyLetter),
          postprocessScaleHotkey: patch.postprocessScaleHotkey === undefined
            ? cur.postprocessScaleHotkey ?? 'Alt+F10'
            : validatePostprocessScaleHotkey(patch.postprocessScaleHotkey),
          overlayPosition: patch.overlayPosition === undefined
            ? cur.overlayPosition
            : validateOverlayPosition(patch.overlayPosition),
          ...(patch.overlayRenderer !== undefined || cur.overlayRenderer !== undefined
            ? {
                overlayRenderer: patch.overlayRenderer === undefined
                  ? cur.overlayRenderer
                  : validateOverlayRenderer(patch.overlayRenderer),
              }
            : {}),
          overlayScale: patch.overlayScale === undefined
            ? cur.overlayScale
            : clampOverlayScale(patch.overlayScale),
          // M6: the overlay text color - REJECTS outside /^#[0-9a-fA-F]{6}$/
          // (the swatches + the type=color input can only produce that
          // shape; a garbage patch must never reach the renderer). The
          // stats NORMALIZE (known ids, deduped - never rejected: the
          // tickboxes can only produce known ids).
          overlayColor: patch.overlayColor === undefined
            ? cur.overlayColor
            : validateOverlayColor(patch.overlayColor),
          overlayLabelColor: patch.overlayLabelColor === undefined
            ? (patch.overlayColor === undefined ? (cur.overlayLabelColor ?? cur.overlayColor) : validateOverlayColor(patch.overlayColor))
            : validateOverlayColor(patch.overlayLabelColor),
          overlayValueColor: patch.overlayValueColor === undefined
            ? (patch.overlayColor === undefined ? (cur.overlayValueColor ?? cur.overlayColor) : validateOverlayColor(patch.overlayColor))
            : validateOverlayColor(patch.overlayValueColor),
          overlayTemperatureUnit: patch.overlayTemperatureUnit === undefined
            ? (cur.overlayTemperatureUnit === 'F' ? 'F' : 'C')
            : validateOverlayTemperatureUnit(patch.overlayTemperatureUnit),
          overlayStats: patch.overlayStats === undefined
            ? cur.overlayStats
            : normalizeOverlayStats(patch.overlayStats),
          // M35: overlay GPU monitoring selection - null/all is the old
          // behavior; the UI supplies durable device keys and the renderer
          // resolves them against the current enumeration.
          overlayDeviceKeys: patch.overlayDeviceKeys === undefined
            ? cur.overlayDeviceKeys
            : normalizeOverlayDeviceKeys(patch.overlayDeviceKeys),
          // M7b: the background box - enabled coerced like overlayEnabled,
          // the color REJECTS outside /^#[0-9a-fA-F]{6}$/ (the swatches +
          // the type=color input can only produce that shape), the opacity
          // CLAMPS to 0..1 (the slider cannot produce an out-of-range
          // value).
          overlayBgEnabled: patch.overlayBgEnabled === undefined
            ? cur.overlayBgEnabled
            : patch.overlayBgEnabled === true,
          overlayBgColor: patch.overlayBgColor === undefined
            ? cur.overlayBgColor
            : validateOverlayBgColor(patch.overlayBgColor),
          overlayBgOpacity: patch.overlayBgOpacity === undefined
            ? cur.overlayBgOpacity
            : clampOverlayBgOpacity(patch.overlayBgOpacity),
          // M17b: the chip-name row labels - coerced like overlayBgEnabled
          // (off = the stock 'CPU '/'GPU ' prefixes).
          overlayChipNames: patch.overlayChipNames === undefined
            ? cur.overlayChipNames
            : patch.overlayChipNames === true,
          // M17e: the overlay polling-rate - CLAMPED to the slider's
          // 100-2000 ms range (never rejected - the slider cannot produce
          // an out-of-range value; a garbage patch degrades to the 600 ms
          // shared default).
          overlayPollMs: patch.overlayPollMs === undefined
            ? cur.overlayPollMs
            : clampOverlayPollMs(patch.overlayPollMs),
          // M24: the overlay THEME - REJECTS outside classic|arc (the
          // Theme row's two buttons can only produce the two ids; a garbage
          // patch must never reach the overlay renderer - the
          // validateOverlayColor pattern).
          overlayTheme: patch.overlayTheme === undefined
            ? cur.overlayTheme
            : validateOverlayTheme(patch.overlayTheme),
          // M143: the ReLive/Shadowplay-style recording status pill is a
          // boolean Overlay preference; absent keeps the current value.
          overlayRecordingPill: patch.overlayRecordingPill === undefined
            ? cur.overlayRecordingPill
            : patch.overlayRecordingPill === true,
          // Recording/Instant Replay desktop toasts are a separate boolean
          // preference; absent keeps the current opt-in value.
          recordingToastsEnabled: patch.recordingToastsEnabled === undefined
            ? cur.recordingToastsEnabled === true
            : patch.recordingToastsEnabled === true,
          // M23: the ADVANCED-overlay fields (the Overlay view's Advanced
          // card persists them through this channel - the M5 overlaySettings
          // pattern, new keys). The letter REJECTS with an honest error when
          // it is not exactly one letter (the rule: Control + <letter> - the
          // letter is the only changeable part; validateOverlayHotkeyLetter
          // normalizes UPPERCASE); the position REJECTS outside
          // left|right (the panel anchors to the PRIMARY display edge).
          // NO scale key - the panel is a fixed compact size.
          advancedOverlayEnabled: patch.advancedOverlayEnabled === undefined
            ? cur.advancedOverlayEnabled
            : patch.advancedOverlayEnabled === true,
          advancedOverlayHotkeyLetter: patch.advancedOverlayHotkeyLetter === undefined
            ? cur.advancedOverlayHotkeyLetter
            : validateOverlayHotkeyLetter(patch.advancedOverlayHotkeyLetter),
          advancedOverlayPosition: patch.advancedOverlayPosition === undefined
            ? cur.advancedOverlayPosition
            : validateAdvancedOverlayPosition(patch.advancedOverlayPosition),
        };
        // M23 THE CROSS-FIELD HOTKEY-COLLISION REJECTION AT THE ENVELOPE
        // (the STRUCTURAL guard - the renderer toasts are UX only):
        // globalShortcut collisions within the SAME app are SILENT (a
        // register REPLACES the same-app registration and returns true - a
        // colliding pair in the store would kill one hotkey with
        // hotkeyRegistered still true and the honest note could not detect
        // it). The envelope therefore REJECTS a patch whose (patched ??)
        // persisted letters would collide - on BOTH sides, symmetrically:
        // an advancedOverlayHotkeyLetter equal to the effective
        // overlayHotkeyLetter, and an overlayHotkeyLetter equal to the
        // effective advancedOverlayHotkeyLetter. Legacy letters normalize
        // to Control+<letter>; chord accelerators compare in canonical form.
        // The rejection throws BEFORE the store write - the store
        // stays unchanged, the save answers the honest error.
        const effectiveOverlayHotkey = patch.overlayHotkeyLetter === undefined
          ? cur.overlayHotkeyLetter
          : patch.overlayHotkeyLetter;
        const effectiveAdvancedHotkey = patch.advancedOverlayHotkeyLetter === undefined
          ? cur.advancedOverlayHotkeyLetter
          : patch.advancedOverlayHotkeyLetter;
        const effectiveScaleHotkey = patch.postprocessScaleHotkey === undefined
          ? cur.postprocessScaleHotkey ?? 'Alt+F10'
          : next.postprocessScaleHotkey;
        if (patch.postprocessScaleHotkey !== undefined
          && (overlayHotkeysCollide(effectiveScaleHotkey, effectiveOverlayHotkey)
            || overlayHotkeysCollide(effectiveScaleHotkey, effectiveAdvancedHotkey))) {
          throw new Error('postprocessScaleHotkey must differ from both overlay hotkeys');
        }
        if (patch.overlayHotkeyLetter !== undefined
          && overlayHotkeysCollide(effectiveScaleHotkey, effectiveOverlayHotkey)) {
          throw new Error('overlayHotkeyLetter must differ from the Scale hotkey');
        }
        if (patch.advancedOverlayHotkeyLetter !== undefined
          && overlayHotkeysCollide(effectiveScaleHotkey, effectiveAdvancedHotkey)) {
          throw new Error('advancedOverlayHotkeyLetter must differ from the Scale hotkey');
        }
        if (patch.advancedOverlayHotkeyLetter !== undefined) {
          if (overlayHotkeysCollide(effectiveAdvancedHotkey, effectiveOverlayHotkey)) {
            throw new Error('advancedOverlayHotkeyLetter must differ from the overlay hotkey (the accelerators would collide)');
          }
        }
        if (patch.overlayHotkeyLetter !== undefined) {
          if (overlayHotkeysCollide(effectiveOverlayHotkey, effectiveAdvancedHotkey)) {
            throw new Error('overlayHotkeyLetter must differ from the advanced overlay hotkey (the accelerators would collide)');
          }
        }
        // M4-D2 (plan F4): derive the startup registration from the merged
        // intent and write it through the startup adapter (write/create when
        // true, delete when false, mock-safe). M152: a multi-GPU
        // profile map is active when at least one mapped profile still exists;
        // the legacy scalar remains a compatibility fallback. A registry
        // failure degrades to the honest save envelope below (never a failed
        // save).
        let hasActiveProfile = Boolean(next.activeProfileId);
        try {
          hasActiveProfile = activeProfileEntries(next, await store.loadProfiles()).length > 0 || hasActiveProfile;
        } catch {
          // Keep the scalar fallback if the profile list is temporarily
          // unavailable; the persisted intent must still be saved.
        }
        let startupError = null;
        try {
          await startup.set(
            next.startWithWindows === true
              || (next.ocOnBoot === true && hasActiveProfile),
          );
        } catch (err) {
          startupError = err;
          // Legacy Run registration keeps the historical best-effort save;
          // packaged task registration reports an explicit UAC failure when
          // startup intent is patched (including a same-value retry); unrelated saves must still
          // reach their runtime reactions even if task registration fails.
        }
        if (patch.arcSleep !== undefined && typeof store.saveSettingsWithArcSleep === 'function') {
          await store.saveSettingsWithArcSleep(next, next.arcSleep, [
            cur.activeProfileIds ?? {}, cur.activeProfileId ?? null,
          ]);
        } else {
          await store.saveSettings(next, [cur.activeProfileIds ?? {}, cur.activeProfileId ?? null]);
        }
        if (patch.postprocessScaleHotkey !== undefined
          && next.postprocessScaleHotkey !== cur.postprocessScaleHotkey) {
          try {
            await onPostprocessScaleHotkeySettings({ postprocessScaleHotkey: next.postprocessScaleHotkey });
          } catch (err) {
            console.log(`[postprocess] Scale hotkey reaction failed: ${err.message}`);
          }
        }
        const hasExplicitStartupIntent = ['startWithWindows', 'ocOnBoot', 'activeProfileId', 'activeProfileIds']
          .some((key) => patch[key] !== undefined);
        if (startupError && startup.registrationMode === 'task' && hasExplicitStartupIntent) throw startupError;
        // M5: the overlay reaction (the rebuildTray pattern) - when any
        // overlay field the PATCH touched actually changed, the injected
        // callback gets the CHANGED fields so main.js applies the new
        // geometry/visibility/hotkey letter + sends 'overlay:settings' to
        // the overlay window. Best effort: a callback failure must never
        // fail the save.
        // M6: the color + the stats ride the same keys - without them a
        // color/stats change would persist but the overlay would never
        // re-render.
        // M7b: the three background keys ride the loop too - without them
        // a bg change persists but onOverlaySettings never fires and the
        // overlay never re-renders (the box would only appear on the next
        // boot).
        // M24: the theme key rides the loop too - without it a theme change
        // persists but onOverlaySettings never fires and the HUD never
        // re-renders (the switch would only apply on the next boot).
        const overlayChanged = {};
        for (const key of ['overlayEnabled', 'overlayRenderer', 'overlayHotkeyLetter', 'overlayPosition', 'overlayScale', 'overlayColor', 'overlayLabelColor', 'overlayValueColor', 'overlayTemperatureUnit', 'overlayStats', 'overlayDeviceKeys', 'overlayBgEnabled', 'overlayBgColor', 'overlayBgOpacity', 'overlayChipNames', 'overlayPollMs', 'overlayTheme', 'overlayRecordingPill']) {
          if (patch[key] !== undefined && next[key] !== cur[key]) overlayChanged[key] = next[key];
        }
        if (Object.keys(overlayChanged).length > 0) {
          try {
            await onOverlaySettings(overlayChanged);
          } catch (err) {
            console.log(`[overlay] settings reaction failed: ${err.message}`);
          }
          const rtssLaneChanged = ['overlayEnabled', 'overlayRenderer', 'overlayDeviceKeys', 'overlayPollMs']
            .some((key) => overlayChanged[key] !== undefined);
          if (rtssLaneChanged) {
            try {
              await requestRtssOverlaySync(next);
            } catch (err) {
              console.log(`[rtss-overlay] telemetry lane sync failed: ${err.message}`);
            }
          }
        }
        // M23: the ADVANCED-overlay reaction (the onOverlaySettings
        // pattern, second consumer) - when any advancedOverlay* field the
        // PATCH touched actually changed, the injected callback gets the
        // CHANGED fields so main.js applies the new
        // geometry/visibility/hotkey letter + sends
        // 'advanced-overlay:settings' to the panel window. Best effort: a
        // callback failure must never fail the save.
        const advancedOverlayChanged = {};
        for (const key of ['advancedOverlayEnabled', 'advancedOverlayHotkeyLetter', 'advancedOverlayPosition', 'overlayStats', 'theme']) {
          if (patch[key] !== undefined && next[key] !== cur[key]) advancedOverlayChanged[key] = next[key];
        }
        if (Object.keys(advancedOverlayChanged).length > 0) {
          try {
            await onAdvancedOverlaySettings(advancedOverlayChanged);
          } catch (err) {
            console.log(`[advanced-overlay] settings reaction failed: ${err.message}`);
          }
        }
        // M17e (round-2 N4, the overlay polling-rate slider): the LIVE
        // RESTART - the device telemetry push reads pollMs ONCE at
        // svc.start(), so a change must stop + restart the push with the
        // new interval (never a next-boot-only change - the user's
        // complaint was the 500 ms cadence). Best effort: a failure leaves
        // the push on the old cadence (the next boot applies the new one).
        // M17e (round-2 N3): the restart loop includes the NULL_DEVICE_KEY
        // entry - its telemetry-map entry carries a stop, so the no-Intel
        // lane honors a changed overlayPollMs too (the device lane already
        // did; the null lane never read the value before - the slider was
        // dead on the GTX 980 box).
        if (overlayChanged.overlayPollMs !== undefined) {
          // Slice B (F2): the dedicated GPU-util lane follows the new
          // effective cadence too - re-created cleanly inside sys-stats
          // (one timer), even when no push lane is currently running to
          // restart below (the lane-start wiring re-applies it then).
          try { sysStats.setGpuUtilLaneCadenceMs?.(overlayChanged.overlayPollMs); } catch { /* best effort */ }
          const ids = [...telemetry.entries()]
            .filter(([, svc]) => typeof svc.stop === 'function')
            .map(([id]) => id);
          for (const id of ids) {
            try { await telemetry.get(id).stop(); } catch { /* best effort */ }
            telemetry.delete(id);
          }
          for (const id of ids) {
            try {
              if (id === NULL_DEVICE_KEY) await startNullTelemetry();
              else await startTelemetry(id);
            } catch { /* best effort */ }
          }
        }
        return next;
        };
        const queuedSave = () => queueSettingsSave(save);
        if (patch?.arcSleep !== undefined && arcSleepController?.withTransaction) {
          return arcSleepController.withTransaction(async (transaction) => {
            const result = await queuedSave();
            await transaction.setSettings(result.arcSleep);
            return result;
          });
        }
        return queuedSave();
      },

      // M3-C-E/M157: the OC mode is persisted per physical GPU. The scalar
      // remains a compatibility fallback for old settings files; an
      // inventory key is required before a mixed-session toggle can be
      // stored or routed to one adapter.
      'oc-mode-get': async (deviceId = null) => {
        if (deviceId !== null && (!Number.isInteger(deviceId) || deviceId < 0)) {
          throw new Error('oc-mode-get takes no payload or a valid device id');
        }
        const s = await store.loadSettings();
        if (deviceId === null) return { ocMode: s.ocMode };
        const target = await modeTarget(deviceId);
        const deviceKey = typeof target?.deviceKey === 'string' ? target.deviceKey : null;
        const { mode: saved, conflict, identityStale } = await persistedDeviceMode(target, s);
        const identityConflict = conflict || identityStale;
        return { ocMode: identityConflict ? 'stock' : saved ?? s.ocMode, deviceKey, ...(identityConflict ? { identityConflict: true } : {}) };
      },

      'oc-mode-set': async (ocMode, deviceId = null, expectedDeviceKey = null, expectedCurrentMode = null) => {
        if (!OC_MODES.includes(ocMode)) {
          throw new Error(`oc-mode-set: ocMode must be one of ${OC_MODES.join(', ')}`);
        }
        if (deviceId !== null) assertValidDeviceId(deviceId);
        if (expectedDeviceKey !== null
          && (typeof expectedDeviceKey !== 'string' || expectedDeviceKey.length === 0)) {
          throw new Error('oc-mode-set: expected device key must be a non-empty string or null');
        }
        if (expectedCurrentMode !== null && !OC_MODES.includes(expectedCurrentMode)) {
          throw new Error(`oc-mode-set: expected current mode must be one of ${OC_MODES.join(', ')} or null`);
        }
        const cur = await store.loadSettings();
        let deviceKey = null;
        let deviceAliases = [];
        let selectedTarget = null;
        if (deviceId !== null) {
          selectedTarget = await modeTarget(deviceId);
          deviceKey = typeof selectedTarget?.deviceKey === 'string' ? selectedTarget.deviceKey : null;
          if (expectedDeviceKey !== null && deviceKey !== expectedDeviceKey) {
            throw new Error('oc-mode-set: device key mismatch');
          }
          const { mode: savedMode, conflict, aliases, identityStale, ambiguousAlias } = await persistedDeviceMode(selectedTarget, cur);
          if (identityStale) throw new Error('oc-mode-set: selected GPU identity changed; refresh and try again');
          deviceAliases = aliases;
          if (ambiguousAlias) throw new Error('oc-mode-set: selected GPU has a shared or stale saved identity alias');
          if (conflict && expectedCurrentMode !== null) throw new Error('oc-mode-set: conflicting saved modes for selected GPU identity');
          const currentMode = savedMode ?? cur.ocMode;
          if (expectedCurrentMode !== null && currentMode !== expectedCurrentMode) {
            throw new Error('oc-mode-set: current mode changed');
          }
        }
        if (deviceId !== null) {
          // Inventory refresh is asynchronous; re-prove the selected session
          // and physical adapter immediately before changing persisted state.
          const latest = await persistedDeviceMode(selectedTarget, cur);
          if (latest.identityStale) throw new Error('oc-mode-set: selected GPU identity changed; refresh and try again');
          if (latest.ambiguousAlias) throw new Error('oc-mode-set: selected GPU has a shared or stale saved identity alias');
          if (latest.conflict && expectedCurrentMode !== null) {
            throw new Error('oc-mode-set: conflicting saved modes for selected GPU identity');
          }
          deviceAliases = latest.aliases;
          if (typeof deviceKey !== 'string' || !deviceAliases.includes(deviceKey)) {
            throw new Error('oc-mode-set: selected GPU identity changed; refresh and try again');
          }
        }
        const ocModes = deviceKey
          ? { ...Object.fromEntries(Object.entries(cur.ocModes ?? {}).filter(([key]) => !deviceAliases.includes(key))), [deviceKey]: ocMode }
          : cur.ocModes;
        // A targeted toggle changes only the keyed override. Keep the scalar
        // as the legacy/default mode for every physical GPU without an
        // override; changing it here would make the other adapter appear to
        // switch modes too. The no-id form retains the old global behavior.
        await store.saveSettings({
          ...cur,
          ...(deviceId === null ? { ocMode } : {}),
          ...(ocModes !== undefined ? { ocModes } : {}),
        });
        // Invalidate only the selected device's caps cache. Its ranges are
        // re-derived from the new mode; every other adapter keeps its own
        // tuning surface untouched.
        if (typeof backend.setOcMode === 'function') {
          await backend.setOcMode(ocMode, deviceId);
        }
        return deviceId === null ? { ocMode } : { ocMode, deviceKey };
      },

      // M4-B: the Advanced OC Mode warning is accepted ONCE and
      // persisted - the renderer shows the disclaimer only on the FIRST
      // Stock->Advanced toggle and skips it on every later boot. There is
      // no revoke path (nothing resets the acceptance), mirroring the
      // waiver's persisted-acceptance pattern.
      'advanced-mode-accepted-get': async (...args) => {
        assertNoPayload(args, 'advanced-mode-accepted-get');
        const s = await store.loadSettings();
        return { accepted: s.advancedModeAccepted === true };
      },

      'advanced-mode-accepted-set': async (...args) => {
        assertNoPayload(args, 'advanced-mode-accepted-set');
        const cur = await store.loadSettings();
        await store.saveSettings({ ...cur, advancedModeAccepted: true });
        return { accepted: true };
      },

      // Rebuild the tray menu after any profile change (M2b-B). The product
      // path injects the tray ref; the default is a no-op so tests and
      // --ui-verify never depend on a tray existing.
      'tray-rebuild': async (...args) => {
        assertNoPayload(args, 'tray-rebuild');
        await rebuildTray();
        return { ok: true };
      },
    };

    // M2D: the mock-featureset channels exist ONLY in mock mode (mock ctx
    // injected by ipc.js/main.js). Real mode has no such channel - invoking
    // it rejects with the honest "No handler registered" 404.
    if (mock) {
      handlers['mock:list-featuresets'] = async (...args) => {
        assertNoPayload(args, 'mock:list-featuresets');
        return mock.listFeaturesets();
      };
      handlers['mock:set-featureset'] = async (id) => {
        if (typeof id !== 'string' || id.length === 0) {
          throw new Error('mock:set-featureset: id must be a non-empty string');
        }
        return mock.setFeatureset(id);
      };
      // M4-D2: the boot-apply flow probe. mock.runBootApply runs the REAL
      // window-path boot apply (applyRunner-less, defaults-fallback
      // skipped - the exact unelevated-boot semantics) and records the
      // outcome in the mock apply log; ui-verify asserts the log records
      // the active profile with no refusal.
      if (typeof mock.runBootApply === 'function') {
        handlers['mock:run-boot-apply'] = async (...args) => {
          assertNoPayload(args, 'mock:run-boot-apply');
          return mock.runBootApply();
        };
      }
      if (typeof mock.bootApplyLog === 'function') {
        handlers['mock:boot-apply-log'] = async (...args) => {
          assertNoPayload(args, 'mock:boot-apply-log');
          return mock.bootApplyLog();
        };
      }
    }

    // Seed the RTSS owner once at boot. The normal dashboard lane is still
    // responsible for the persisted primary GPU; this starts only the other
    // selected physical adapters so the native OSD is multi-GPU from its
    // first sample, even when no legacy HUD renderer exists.
    if (rtssOverlay && !nativeTelemetry) {
      const lifecycle = rtssOverlayLifecycle;
      const syncGeneration = ++rtssOverlaySyncGeneration;
      void store.loadSettings()
        .then((settings) => syncRtssOverlayTelemetry(settings, lifecycle, syncGeneration))
        .catch((err) => console.log(`[rtss-overlay] initial telemetry sync failed: ${err.message}`));
    }

    return { handlers, stopAllTelemetry };
}
