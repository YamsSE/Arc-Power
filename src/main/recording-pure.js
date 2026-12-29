// Pure contracts shared by the Recording main-process seams and tests.
import path from 'node:path';

export const RECORDING_SCHEMA_VERSION = 2;
export const RECORDING_MODES = ['manual', 'clips'];
export const RECORDING_RUNTIME_DIRECTORY = 'recording-runtime';
export const RECORDING_AUDIO_SOURCE_MODES = Object.freeze(['system', 'custom']);
export const RECORDING_CAPTURE_TARGET_TYPES = Object.freeze(['display', 'window']);
export const RECORDING_CAPTURE_COLOR_MODES = Object.freeze(['auto', 'sdr', 'hdr']);
export const RECORDING_RATE_CONTROLS = Object.freeze(['CBR', 'VBR', 'CQP', 'ICQ']);
export const RECORDING_KEYFRAME_INTERVAL_SEC_VALUES = Object.freeze([1, 2, 4, 6]);
export const RECORDING_TARGET_USAGES = Object.freeze(['quality', 'balanced', 'speed']);
export const RECORDING_BFRAMES_VALUES = Object.freeze([0, 1, 2, 3]);
export const RECORDING_RATE_CONTROL_QUALITY_MIN = 1;
export const RECORDING_RATE_CONTROL_QUALITY_MAX = 63;
// The texture-sharing QSV encoders can only consume frames created on the
// display-output adapter. When a user explicitly selects another physical
// Intel adapter, Arc Power uses the matching non-texture QSV variant so the
// capture frames can be uploaded to that encoder's device.
export const RECORDING_NON_DISPLAY_ENCODER_IDS = Object.freeze({
  obs_qsv11_v2: 'obs_qsv11_soft_v2',
  obs_qsv11_hevc: 'obs_qsv11_hevc_soft',
  obs_qsv11_av1: 'obs_qsv11_av1_soft',
});

export function recordingRuntimeEncoderIdForTarget(encoderId, displayActive) {
  if (displayActive !== false) return encoderId;
  return RECORDING_NON_DISPLAY_ENCODER_IDS[encoderId] ?? encoderId;
}

export function recordingEncoderCodecOf(encoderId) {
  const value = typeof encoderId === 'string' ? encoderId : '';
  const known = ['obs_qsv11_av1', 'obs_qsv11_hevc', 'obs_qsv11_v2'];
  if (known.includes(value)) return value;
  const prefix = 'arc-gpu-encoder:v1:';
  if (!value.startsWith(prefix)) return null;
  try {
    const encoded = value.slice(prefix.length);
    const binary = globalThis.atob(encoded.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - encoded.length % 4) % 4));
    const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
    const parsed = JSON.parse(new TextDecoder().decode(bytes));
    const codec = parsed?.codec ?? parsed?.c;
    return known.includes(codec) ? codec : null;
  } catch {
    try {
      const parsed = JSON.parse(decodeURIComponent(value.slice(prefix.length)));
      const codec = parsed?.codec ?? parsed?.c;
      return known.includes(codec) ? codec : null;
    } catch { return null; }
  }
}

export function recordingRateControlQualityMax(rateControl, encoderId) {
  if (rateControl === 'CQP' && recordingEncoderCodecOf(encoderId) === 'obs_qsv11_av1') return 63;
  return 51;
}
export const RECORDING_CLIP_NAME_PHRASES = Object.freeze([
  'Great Play', 'Nice Shot', 'Outplay', 'Genius Play', 'Beautiful Moment', 'Arc Moment', 'Crazy Clip',
]);
const LEGACY_RECORDING_MODES = Object.freeze({
  'manual-only': 'manual',
  'full-matches': 'manual',
  'clips-only': 'clips',
  'always-on': 'manual',
});
export const RECORDING_FPS = [30, 60, 120];
export const RECORDING_FPS_MIN = 1;
export const RECORDING_FPS_MAX = 360;
export const RECORDING_RESOLUTIONS = [
  { id: 'default', width: 0, height: 0, label: 'Default' },
  { id: '480p', width: 854, height: 480, label: '480p' },
  { id: '720p', width: 1280, height: 720, label: '720p' },
  { id: '900p', width: 1600, height: 900, label: '900p' },
  { id: '1080p', width: 1920, height: 1080, label: '1080p' },
  { id: '1440p', width: 2560, height: 1440, label: '1440p' },
  { id: '4k', width: 3840, height: 2160, label: '4K' },
];
// Video-only bitrate guidance in Kbps. 4K intentionally has an open-ended
// practical upper range, represented by a generous UI/storage ceiling while
// retaining the requested 15,000-25,000+ guidance.
export const RECORDING_BITRATE_RANGES = Object.freeze({
  default: Object.freeze({ min: 4000, max: 8000, step: 100, default: 8000, label: '4,000–8,000 Kbps' }),
  '480p': Object.freeze({ min: 1500, max: 2500, step: 100, default: 2000, label: '1,500–2,500 Kbps' }),
  '720p': Object.freeze({ min: 2500, max: 5000, step: 100, default: 3500, label: '2,500–5,000 Kbps' }),
  '900p': Object.freeze({ min: 3500, max: 7000, step: 100, default: 5000, label: '3,500–7,000 Kbps' }),
  '1080p': Object.freeze({ min: 4000, max: 8000, step: 100, default: 6000, label: '4,000–8,000 Kbps' }),
  '1440p': Object.freeze({ min: 8000, max: 12000, step: 100, default: 10000, label: '8,000–12,000 Kbps' }),
  '4k': Object.freeze({ min: 15000, max: 50000, step: 500, default: 20000, label: '15,000–25,000+ Kbps' }),
});
export const DEFAULT_RECORDING_SETTINGS = Object.freeze({
  location: '',
  runtimePath: '',
  mode: 'manual',
  fps: 60,
  resolution: '1080p',
  encoderId: 'automatic',
  rateControl: 'CBR',
  bitrateKbps: 8000,
  maxBitrateKbps: 8000,
  rateControlQuality: 23,
  // Intel QSV-only encoder tuning. Null means Auto: the payload builders
  // keep the established per-codec defaults (keyint 1s H.264 / 2s else,
  // B-frames 0 / 3, plugin TU4 vs built-in quality) byte-identically.
  keyframeIntervalSec: null,
  targetUsage: null,
  bFrames: null,
  captureTarget: {
    type: 'display',
    displayId: 'primary',
    windowHandle: 0,
    processName: '',
    executablePath: '',
    windowTitle: '',
    windowClass: '',
  },
  captureColorMode: 'auto',
  showCursor: false,
  replayLengthSec: 30,
  instantReplayAutoStart: false,
  replayMarkersEnabled: true,
  audio: {
    microphone: { enabled: false, deviceId: '', volume: 1, mono: false },
    system: { enabled: true, deviceId: '', volume: 1 },
    sourceMode: 'system',
    customProcesses: [],
  },
  hotkeys: { toggle: 'F9', saveClip: 'F8', screenshot: 'F7', marker: 'F6' },
});
export const RECORDING_MARKER_MAX_COUNT = 500;
export const RECORDING_MARKER_LABEL_MAX_LENGTH = 80;
export const RECORDING_EDITOR_VERSION = 1;
export const SAFE_VIDEO_EXTENSIONS = Object.freeze(['.mp4', '.mkv', '.mov', '.webm', '.m4v']);
export const ASCENT_MAX_MESSAGE_BYTES = 8096;

// Ascent's concrete adapter_target contract uses the DXGI LUID as two fixed-
// width hexadecimal DWORDs. Keep this formatter electron-free so the bridge
// contract is unit-testable without live hardware.
export function formatDxgiLuid(value) {
  if (!value || !Number.isSafeInteger(Number(value.low)) || !Number.isSafeInteger(Number(value.high))) return null;
  const hex = (part) => `0x${(Number(part) >>> 0).toString(16).padStart(8, '0').toUpperCase()}`;
  return `${hex(value.high)}:${hex(value.low)}`;
}

/** Normalize a DXGI LUID supplied by either the Windows inventory or the
 * native adapter bridge. Windows controller snapshots can cross the JSON
 * boundary as an object, a decimal high:low pair, or Ascent's hex pair. */
export function normalizeDxgiLuid(value) {
  if (value && typeof value === 'object') return formatDxgiLuid(value);
  if (typeof value !== 'string') return null;
  const match = value.trim().match(/^(-?(?:0x)?[0-9a-f]+):(-?(?:0x)?[0-9a-f]+)$/i);
  if (!match) return null;
  const parsePart = (text) => {
    const base = /^-?0x/i.test(text) || /[a-f]/i.test(text) ? 16 : 10;
    const number = Number.parseInt(text, base);
    return Number.isSafeInteger(number) ? number : null;
  };
  const high = parsePart(match[1]);
  const low = parsePart(match[2]);
  return high === null || low === null ? null : formatDxgiLuid({ high, low });
}

/** One LUID part, gated like TS luidPartOf but stricter on bare strings:
 *  numbers keep the safe-integer check; strings must be decimal digits or
 *  0x-prefixed hex. Every other type (boolean, null, object) and every
 *  other string form ("", "1e3", ...) is rejected, never Number()-coerced. */
function recordingLuidPart(value) {
  if (typeof value === 'number') return Number.isSafeInteger(value) ? value : null;
  if (typeof value !== 'string') return null;
  const text = value.trim();
  if (!/^-?(?:0x[0-9a-f]+|\d+)$/i.test(text)) return null;
  const number = Number.parseInt(text, /^-?0x/i.test(text) ? 16 : 10);
  return Number.isSafeInteger(number) ? number : null;
}

/** Normalize any LUID-bearing shape (hex/dec pair, {low,high}, [low,high])
 *  to Ascent's hex pair. Malformed values return null, never coerced. */
export function normalizeRecordingLuid(value) {
  if (typeof value === 'string') return normalizeDxgiLuid(value);
  if (Array.isArray(value) && value.length >= 2) {
    const low = recordingLuidPart(value[0]);
    const high = recordingLuidPart(value[1]);
    return low === null || high === null ? null : formatDxgiLuid({ low, high });
  }
  if (value && typeof value === 'object') {
    const low = value.low ?? value.LowPart ?? value.lowPart;
    const high = value.high ?? value.HighPart ?? value.highPart;
    if (low === undefined || high === undefined) return null;
    const lowNumber = recordingLuidPart(low);
    const highNumber = recordingLuidPart(high);
    return lowNumber === null || highNumber === null
      ? null
      : formatDxgiLuid({ low: lowNumber, high: highNumber });
  }
  return null;
}

/** Unified device LUID precedence: osLuid/osController.luid -> luid ->
 *  adapterLuid -> utilizationLuid. First normalizable candidate wins. */
export function recordingDeviceLuid(device) {
  if (!device || typeof device !== 'object') return null;
  const candidates = [device.osLuid, device.osController?.luid, device.luid, device.adapterLuid, device.utilizationLuid];
  for (const candidate of candidates) {
    const luid = normalizeRecordingLuid(candidate);
    if (luid) return luid;
  }
  return null;
}

/** Probe-usable encoder ids from a vid_encs/state inventory: raw valid==true
 *  rows and processed probeValid rows, excluding start-rejected rows. */
export function recordingProbeUsableEncoderIds(encoders) {
  const usable = new Set();
  for (const encoder of Array.isArray(encoders) ? encoders : []) {
    if (!encoder || typeof encoder.type !== 'string' || !encoder.type) continue;
    if (encoder.startTested === true && encoder.startSupported === false) continue;
    if (encoder.probeValid === false) continue;
    if (encoder.valid === true || encoder.probeValid === true) usable.add(encoder.type);
  }
  return usable;
}

/** Resolve the runtime encoder id, validating a proposed _soft variant
 *  against the probe-usable set when an inventory is supplied. Falls back
 *  to the texture/display id when usable; otherwise fails specifically. */
export function recordingValidatedRuntimeEncoderId(encoderId, displayActive, encoders) {
  const proposed = recordingRuntimeEncoderIdForTarget(encoderId, displayActive);
  if (!Array.isArray(encoders)) return proposed;
  const usable = recordingProbeUsableEncoderIds(encoders);
  if (usable.has(proposed)) return proposed;
  if (proposed !== encoderId && usable.has(encoderId)) return encoderId;
  const error = new Error(`Runtime encoder '${proposed}' is not reported usable by the recording runtime. Usable encoders: ${[...usable].join(', ') || 'none'}.`);
  error.code = 'UNSUPPORTED_ENCODER';
  throw error;
}

/** The only adapter_target shape ever sent to Ascent: a resolved LUID. */
export function recordingAdapterTargetPayload(target) {
  if (!target || typeof target !== 'object') return null;
  const candidates = [target.luid, target.adapterLuid, target.adapter_luid, target.utilizationLuid, target.l, target.osLuid, target.osController?.luid];
  for (const candidate of candidates) {
    const luid = normalizeRecordingLuid(candidate);
    if (luid) return { luid };
  }
  return null;
}

export function recordingBitrateRange(resolution = DEFAULT_RECORDING_SETTINGS.resolution) {
  return RECORDING_BITRATE_RANGES[resolution] ?? RECORDING_BITRATE_RANGES.default;
}

function evenDimension(value, fallback) {
  const numeric = Number(value);
  if (!Number.isFinite(numeric) || numeric <= 1) return fallback;
  const rounded = Math.max(2, Math.round(numeric));
  return rounded % 2 === 0 ? rounded : rounded + 1;
}

/**
 * Resolution presets are named by their vertical output size. The horizontal
 * size follows the selected display/window so a 1440p ultrawide source stays
 * ultrawide instead of being squeezed into a 16:9 canvas.
 */
export function recordingOutputDimensions(resolution = 'default', captureWidth = 1920, captureHeight = 1080) {
  const sourceWidth = evenDimension(captureWidth, 1920);
  const sourceHeight = evenDimension(captureHeight, 1080);
  const preset = RECORDING_RESOLUTIONS.find((item) => item.id === resolution);
  if (!preset || preset.height <= 0) return { width: sourceWidth, height: sourceHeight };
  const outputHeight = evenDimension(preset.height, sourceHeight);
  return {
    width: evenDimension(outputHeight * (sourceWidth / sourceHeight), sourceWidth),
    height: outputHeight,
  };
}

export function clampRecordingBitrate(value, resolution = DEFAULT_RECORDING_SETTINGS.resolution) {
  const range = recordingBitrateRange(resolution);
  const numeric = Number.isFinite(value) ? Math.round(value) : range.default;
  const clamped = Math.min(range.max, Math.max(range.min, numeric));
  return Math.round(clamped / range.step) * range.step;
}

// Bitrate guidance is informational only. Persist a valid positive value
// exactly as entered; the selected resolution must never rewrite it.
export function normalizeRecordingBitrate(value, fallback = DEFAULT_RECORDING_SETTINGS.bitrateKbps) {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : fallback;
}

/**
 * Keep the preset list useful in the UI, but accept any practical integer
 * frame rate when the user chooses Custom. The bounds protect the bundled
 * encoder/runtime from invalid capture requests without rewriting a valid
 * custom value to a recommended preset.
 */
export function normalizeRecordingFps(value, fallback = DEFAULT_RECORDING_SETTINGS.fps) {
  const numeric = (typeof value === 'number' || (typeof value === 'string' && value.trim() !== '')) ? Number(value) : NaN;
  const fallbackNumeric = (typeof fallback === 'number' || (typeof fallback === 'string' && fallback.trim() !== '')) ? Number(fallback) : NaN;
  const safeFallback = Number.isFinite(fallbackNumeric)
    ? Math.min(RECORDING_FPS_MAX, Math.max(RECORDING_FPS_MIN, Math.round(fallbackNumeric)))
    : DEFAULT_RECORDING_SETTINGS.fps;
  if (!Number.isFinite(numeric)) return safeFallback;
  return Math.min(RECORDING_FPS_MAX, Math.max(RECORDING_FPS_MIN, Math.round(numeric)));
}

function normalizeAudioVolume(value, fallback = 1) {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 && value <= 1 ? value : fallback;
}

function normalizeAudioDeviceId(value) {
  return typeof value === 'string' && value.length <= 512 ? value.trim() : '';
}

function normalizeProcessName(value) {
  if (typeof value !== 'string') return null;
  const name = value.trim();
  return name && name.length <= 256 && !/[\\/\0\r\n]/.test(name) ? name : null;
}

export function normalizeRecordingCaptureTarget(raw = {}) {
  const source = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  const type = RECORDING_CAPTURE_TARGET_TYPES.includes(source.type) ? source.type : 'display';
  const displayId = typeof source.displayId === 'string' && source.displayId.trim().length <= 128
    ? source.displayId.trim() || 'primary'
    : 'primary';
  const windowHandle = Number.isSafeInteger(source.windowHandle) && source.windowHandle >= 0 && source.windowHandle <= 0xffffffff
    ? source.windowHandle
    : 0;
  const processName = normalizeProcessName(source.processName) ?? '';
  const executablePath = typeof source.executablePath === 'string' && source.executablePath.length <= 4096
    ? source.executablePath.trim()
    : '';
  const windowTitle = typeof source.windowTitle === 'string' && source.windowTitle.length <= 512
    ? source.windowTitle.trim()
    : '';
  const windowClass = typeof source.windowClass === 'string' && source.windowClass.length <= 256
    ? source.windowClass.trim()
    : '';
  return { type, displayId, windowHandle, processName, executablePath, windowTitle, windowClass };
}

export function normalizeRecordingAudioSettings(raw = {}) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const microphone = {
    ...DEFAULT_RECORDING_SETTINGS.audio.microphone,
    ...(source.microphone && typeof source.microphone === 'object' ? source.microphone : {}),
  };
  const system = {
    ...DEFAULT_RECORDING_SETTINGS.audio.system,
    ...(source.system && typeof source.system === 'object' ? source.system : {}),
  };
  const processNames = Array.isArray(source.customProcesses) ? source.customProcesses : [];
  return {
    microphone: {
      enabled: microphone.enabled === true,
      deviceId: normalizeAudioDeviceId(microphone.deviceId),
      volume: normalizeAudioVolume(microphone.volume),
      mono: microphone.mono === true,
    },
    system: {
      enabled: system.enabled !== false,
      deviceId: normalizeAudioDeviceId(system.deviceId),
      volume: normalizeAudioVolume(system.volume),
    },
    sourceMode: RECORDING_AUDIO_SOURCE_MODES.includes(source.sourceMode) ? source.sourceMode : 'system',
    customProcesses: [...new Set(processNames.map(normalizeProcessName).filter(Boolean))].slice(0, 3),
  };
}

export function validateRecordingProcessNames(value) {
  if (!Array.isArray(value) || value.length > 3) throw new Error('At most three custom process names are allowed');
  const names = value.map(normalizeProcessName);
  if (names.some((name) => !name)) throw new Error('Custom process names must be non-empty names without paths');
  return [...new Set(names)];
}

export function recordingFileName(kind = 'recording', random = Math.random) {
  const sample = () => {
    const value = Number(random());
    return Number.isFinite(value) ? Math.min(0.999999999, Math.max(0, value)) : Math.random();
  };
  const number = String(100 + Math.floor(sample() * 900));
  if (kind === 'clip') return `${RECORDING_CLIP_NAME_PHRASES[Math.floor(sample() * RECORDING_CLIP_NAME_PHRASES.length)]} ${number}.mp4`;
  if (kind === 'recording') return `Arc Recording ${number}.mp4`;
  throw new Error('Unknown recording filename kind');
}

export function collisionSafeRecordingPath(root, kind, { exists = () => false, random = Math.random, maxAttempts = 900 } = {}) {
  const base = path.resolve(root);
  for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
    const fileName = recordingFileName(kind, random);
    const candidate = path.join(base, fileName);
    if (!exists(candidate)) return candidate;
  }
  throw new Error('Could not allocate a unique recording filename');
}

function boundedString(value, fallback = '', max = 1024) {
  return typeof value === 'string' && value.length <= max ? value : fallback;
}

function optionalEncoderString(value, max = 256) {
  return typeof value === 'string' && value.length <= max && value.trim() ? value : undefined;
}

export function recordingAbsolutePath(value, label = 'location') {
  if (typeof value !== 'string' || value.length > 4096 || !value.trim()) throw new Error(`${label} must be a non-empty path`);
  const candidate = value.trim();
  if (!path.isAbsolute(candidate) && !path.win32.isAbsolute(candidate)) throw new Error(`${label} must be an absolute path`);
  return path.resolve(candidate);
}

const ELECTRON_MODIFIERS = new Map([
  ['commandorcontrol', 'CommandOrControl'],
  ['cmdorcontrol', 'CommandOrControl'],
  ['control', 'Control'],
  ['ctrl', 'Control'],
  ['alt', 'Alt'],
  ['shift', 'Shift'],
]);

function canonicalAccelerator(value) {
  if (typeof value !== 'string') return null;
  const parts = value.trim().replace(/\s+/g, '').split('+');
  if (parts.length < 1 || parts.some((part) => !part)) return null;
  const key = parts.pop().toUpperCase();
  if (!/^(?:F(?:[1-9]|1[0-9]|2[0-4])|[A-Z0-9])$/.test(key)) return null;
  const modifiers = [];
  for (const part of parts) {
    const modifier = ELECTRON_MODIFIERS.get(part.toLowerCase());
    if (!modifier || modifiers.includes(modifier)) return null;
    modifiers.push(modifier);
  }
  // Electron accepts modifier combinations in either order. Preserve the
  // user's order after spelling normalization so a configured accelerator is
  // stable when it is displayed and reloaded (for example Alt+Control+F9).
  return [...modifiers, key].join('+');
}

export function normalizeRecordingAccelerator(value, fallback) {
  const normalized = canonicalAccelerator(value);
  if (normalized) return normalized;
  const normalizedFallback = canonicalAccelerator(fallback);
  return normalizedFallback ?? fallback;
}

function normalizeHotkey(value, fallback) {
  // An explicitly blank shortcut is an intentional opt-out. Missing fields
  // still use the established defaults, while whitespace-only input is also
  // treated as disabled after the user clears a control.
  if (typeof value === 'string' && value.trim() === '') return '';
  return normalizeRecordingAccelerator(boundedString(value, fallback, 32), fallback);
}

export function normalizeRecordingSettings(raw = {}) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const resolution = RECORDING_RESOLUTIONS.some((item) => item.id === source.resolution)
    ? source.resolution : DEFAULT_RECORDING_SETTINGS.resolution;
  const bitrate = normalizeRecordingBitrate(source.bitrateKbps);
  const rateControl = RECORDING_RATE_CONTROLS.includes(source.rateControl) ? source.rateControl : DEFAULT_RECORDING_SETTINGS.rateControl;
  const encoderId = boundedString(source.encoderId, DEFAULT_RECORDING_SETTINGS.encoderId, 128);
  const maxBitrate = Math.max(bitrate, normalizeRecordingBitrate(source.maxBitrateKbps, DEFAULT_RECORDING_SETTINGS.maxBitrateKbps));
  const qualityMax = recordingRateControlQualityMax(rateControl, encoderId);
  const quality = Number.isSafeInteger(source.rateControlQuality)
    ? Math.min(qualityMax, Math.max(RECORDING_RATE_CONTROL_QUALITY_MIN, source.rateControlQuality))
    : DEFAULT_RECORDING_SETTINGS.rateControlQuality;
  const replayLength = Number.isFinite(source.replayLengthSec) ? Math.round(source.replayLengthSec) : DEFAULT_RECORDING_SETTINGS.replayLengthSec;
  const keyframeIntervalSec = RECORDING_KEYFRAME_INTERVAL_SEC_VALUES.includes(source.keyframeIntervalSec)
    ? source.keyframeIntervalSec : null;
  const targetUsage = RECORDING_TARGET_USAGES.includes(source.targetUsage) ? source.targetUsage : null;
  const bFrames = RECORDING_BFRAMES_VALUES.includes(source.bFrames) ? source.bFrames : null;
  const hotkeys = source.hotkeys && typeof source.hotkeys === 'object' ? source.hotkeys : {};
  // Prefer an explicitly saved toggle, including an empty value. For older
  // settings, retain a customized Start key; if Start is still the historic
  // F9 default but Stop was customized, carry that Stop key into the toggle.
  const legacyStart = normalizeHotkey(hotkeys.start, DEFAULT_RECORDING_SETTINGS.hotkeys.toggle);
  const legacyStop = normalizeHotkey(hotkeys.stop, 'F10');
  const toggleHotkey = Object.hasOwn(hotkeys, 'toggle')
    ? normalizeHotkey(hotkeys.toggle, DEFAULT_RECORDING_SETTINGS.hotkeys.toggle)
    : legacyStart !== DEFAULT_RECORDING_SETTINGS.hotkeys.toggle
      ? legacyStart
      : legacyStop !== 'F10' ? legacyStop : legacyStart;
  return {
    location: boundedString(source.location, DEFAULT_RECORDING_SETTINGS.location, 4096),
    runtimePath: boundedString(source.runtimePath, DEFAULT_RECORDING_SETTINGS.runtimePath, 4096),
    mode: RECORDING_MODES.includes(source.mode)
      ? source.mode
      : (LEGACY_RECORDING_MODES[source.mode] ?? DEFAULT_RECORDING_SETTINGS.mode),
    fps: normalizeRecordingFps(source.fps),
    resolution,
    encoderId,
    rateControl,
    bitrateKbps: bitrate,
    maxBitrateKbps: maxBitrate,
    rateControlQuality: quality,
    keyframeIntervalSec,
    targetUsage,
    bFrames,
    captureTarget: normalizeRecordingCaptureTarget(source.captureTarget),
    captureColorMode: RECORDING_CAPTURE_COLOR_MODES.includes(source.captureColorMode)
      ? source.captureColorMode
      : DEFAULT_RECORDING_SETTINGS.captureColorMode,
    showCursor: source.showCursor === true,
    replayLengthSec: Math.min(3600, Math.max(5, replayLength)),
    audio: normalizeRecordingAudioSettings({ ...DEFAULT_RECORDING_SETTINGS.audio, ...(source.audio ?? {}) }),
    hotkeys: {
      toggle: toggleHotkey,
      saveClip: normalizeHotkey(hotkeys.saveClip, DEFAULT_RECORDING_SETTINGS.hotkeys.saveClip),
      screenshot: normalizeHotkey(hotkeys.screenshot, DEFAULT_RECORDING_SETTINGS.hotkeys.screenshot),
      marker: normalizeHotkey(hotkeys.marker, DEFAULT_RECORDING_SETTINGS.hotkeys.marker),
    },
    instantReplayAutoStart: source.instantReplayAutoStart === true,
    replayMarkersEnabled: source.replayMarkersEnabled !== false,
  };
}

function markerText(value, fallback = '') {
  if (typeof value !== 'string') return fallback;
  const normalized = value.replace(/[\u0000-\u001f\u007f]/g, ' ').replace(/\s+/g, ' ').trim();
  return normalized.slice(0, RECORDING_MARKER_LABEL_MAX_LENGTH);
}

export function normalizeRecordingMarker(raw = {}, { now = new Date().toISOString() } = {}) {
  const source = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  const id = typeof source.id === 'string' && /^[a-zA-Z0-9_-]{8,128}$/.test(source.id) ? source.id : null;
  const sourceSessionIdValue = source.sourceSessionId ?? source.sessionId;
  const sourceSessionId = typeof sourceSessionIdValue === 'string' && sourceSessionIdValue.trim().length <= 128 ? sourceSessionIdValue.trim() : null;
  const clipId = typeof source.clipId === 'string' && /^[a-zA-Z0-9_-]{8,128}$/.test(source.clipId) ? source.clipId : null;
  const sourceAtMsValue = source.sourceAtMs ?? source.atMs;
  const sourceAtMs = Number.isFinite(sourceAtMsValue) ? Math.min(86_400_000, Math.max(0, Math.round(sourceAtMsValue))) : null;
  const label = markerText(source.label, 'Marker');
  const createdAt = typeof source.createdAt === 'string' && source.createdAt.length <= 64 ? source.createdAt : now;
  if (!id || (!sourceSessionId && !clipId) || sourceAtMs === null || !label) return null;
  return { id, ...(clipId ? { clipId } : {}), ...(sourceSessionId ? { sourceSessionId } : {}), sourceAtMs, label, createdAt };
}

export function normalizeRecordingMarkers(value, options = {}) {
  if (!Array.isArray(value)) return [];
  const seen = new Set();
  return value.map((item) => normalizeRecordingMarker(item, options)).filter((item) => {
    if (!item || seen.has(item.id)) return false;
    seen.add(item.id);
    return true;
  }).slice(-RECORDING_MARKER_MAX_COUNT);
}

function normalizeRecordingMarkerSummary(raw = {}) {
  const source = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  const id = typeof source.id === 'string' && /^[a-zA-Z0-9_-]{8,128}$/.test(source.id) ? source.id : null;
  const atMs = Number.isFinite(source.atMs) ? Math.min(86_400_000, Math.max(0, Math.round(source.atMs))) : null;
  const label = markerText(source.label, 'Marker');
  const createdAt = typeof source.createdAt === 'string' && source.createdAt.length <= 64 ? source.createdAt : new Date(0).toISOString();
  return id && atMs !== null && label ? { id, atMs, label, createdAt } : null;
}

export function normalizeRecordingApmSamples(value) {
  if (!Array.isArray(value)) return [];
  const samples = value.map((item) => {
    if (!item || typeof item !== 'object' || Array.isArray(item)) return null;
    const atMs = Number.isFinite(item.atMs) ? Math.min(86_400_000, Math.max(0, Math.round(item.atMs))) : null;
    const apm = Number.isFinite(item.apm) ? Math.min(6000, Math.max(0, Math.round(item.apm))) : null;
    return atMs === null || apm === null ? null : { atMs, apm };
  }).filter(Boolean);
  samples.sort((left, right) => left.atMs - right.atMs);
  return samples.slice(0, 86_400);
}

export function mapRecordingApmSamplesToClip(samples, { sourceStartMs = 0, sourceEndMs = 86_400_000 } = {}) {
  const start = Number.isFinite(sourceStartMs) ? Math.max(0, Math.round(sourceStartMs)) : 0;
  const end = Number.isFinite(sourceEndMs) ? Math.max(start, Math.round(sourceEndMs)) : 86_400_000;
  return normalizeRecordingApmSamples(samples)
    .filter((sample) => sample.atMs >= start && sample.atMs <= end)
    .map((sample) => ({ atMs: sample.atMs - start, apm: sample.apm }));
}

/**
 * Map session-relative markers into one saved replay interval. The returned
 * retained list is the complete marker sidecar after consuming only markers
 * that overlap the supplied interval; markers from other sessions and other
 * clips remain available for later saves.
 */
export function mapRecordingMarkersToClip(markers, {
  sourceSessionId = null,
  sourceStartMs = null,
  sourceEndMs = null,
} = {}) {
  const normalized = normalizeRecordingMarkers(markers);
  const session = typeof sourceSessionId === 'string' && sourceSessionId.trim() ? sourceSessionId.trim() : null;
  const start = Number.isFinite(sourceStartMs) ? Math.max(0, Math.round(sourceStartMs)) : null;
  const end = Number.isFinite(sourceEndMs) ? Math.max(0, Math.round(sourceEndMs)) : null;
  if (!session || start === null || end === null || end < start) {
    return {
      mapped: false,
      reason: 'interval-unavailable',
      attached: [],
      retained: normalized,
    };
  }
  const attached = [];
  const retained = [];
  for (const marker of normalized) {
    const overlaps = marker.sourceSessionId === session && marker.sourceAtMs >= start && marker.sourceAtMs <= end;
    if (overlaps) {
      attached.push({
        id: marker.id,
        atMs: marker.sourceAtMs - start,
        label: marker.label,
        createdAt: marker.createdAt,
      });
    } else {
      retained.push(marker);
    }
  }
  attached.sort((a, b) => a.atMs - b.atMs || a.createdAt.localeCompare(b.createdAt) || a.id.localeCompare(b.id));
  return { mapped: true, reason: null, attached, retained };
}

export function normalizeRecordingClip(clip = {}) {
  if (!clip || typeof clip !== 'object') return null;
  const id = typeof clip.id === 'string' && /^[a-zA-Z0-9_-]{8,128}$/.test(clip.id) ? clip.id : null;
  const relativePath = typeof clip.relativePath === 'string' && clip.relativePath.length <= 4096 ? clip.relativePath : null;
  if (!id || !relativePath || !safeVideoExtension(relativePath) || isRecordingTemporaryArtifact(relativePath)) return null;
  const seenSummaryIds = new Set();
  const markerSummaries = (Array.isArray(clip.markerSummaries ?? clip.markers) ? (clip.markerSummaries ?? clip.markers) : [])
    .map(normalizeRecordingMarkerSummary)
    .filter((marker) => marker && !seenSummaryIds.has(marker.id) && seenSummaryIds.add(marker.id))
    .slice(0, 100);
  const apmSamples = normalizeRecordingApmSamples(clip.apmSamples);
  const apmAverage = Number.isFinite(clip.apmAverage) ? Math.min(6000, Math.max(0, Math.round(clip.apmAverage))) : null;
  const apmPeak = Number.isFinite(clip.apmPeak) ? Math.min(6000, Math.max(0, Math.round(clip.apmPeak))) : null;
  const apmAvailable = typeof clip.apmAvailable === 'boolean' ? clip.apmAvailable : null;
  return {
    ...clip,
    id,
    relativePath,
    fileName: typeof clip.fileName === 'string' && clip.fileName.length <= 512 ? clip.fileName : path.basename(relativePath),
    createdAt: typeof clip.createdAt === 'string' ? clip.createdAt : new Date(0).toISOString(),
    ...(markerSummaries.length ? { markerSummaries } : {}),
    ...(apmSamples.length ? { apmSamples } : {}),
    ...(apmAverage !== null ? { apmAverage } : {}),
    ...(apmPeak !== null ? { apmPeak } : {}),
    ...(apmAvailable !== null ? { apmAvailable } : {}),
    ...(Number.isInteger(clip.editorVersion) && clip.editorVersion > 0 ? { editorVersion: clip.editorVersion } : {}),
  };
}

export function normalizeEncoderStates(value) {
  if (!Array.isArray(value)) return [];
  return value.filter((item) => item && typeof item === 'object' && typeof item.type === 'string')
    .map((item) => {
      const deviceKey = optionalEncoderString(item.deviceKey);
      const deviceName = optionalEncoderString(item.deviceName);
      const adapterName = optionalEncoderString(item.adapterName);
      const gpuName = optionalEncoderString(item.gpuName);
      return {
        type: item.type.slice(0, 128),
        description: boundedString(item.description, item.type, 256),
        enumerated: true,
        probeValid: item.probeValid === true || item.valid === true,
        startTested: item.startTested === true,
        startSupported: item.startSupported !== false,
        code: Number.isInteger(item.code) ? item.code : null,
        status: boundedString(item.status, '', 256),
        ...(deviceKey !== undefined ? { deviceKey } : {}),
        ...(deviceName !== undefined ? { deviceName } : {}),
        ...(adapterName !== undefined ? { adapterName } : {}),
        ...(gpuName !== undefined ? { gpuName } : {}),
      };
    });
}

export function safeVideoExtension(filePath) {
  const ext = path.extname(String(filePath)).toLowerCase();
  return SAFE_VIDEO_EXTENSIONS.includes(ext) ? ext : null;
}

// Native replay captures and editor intermediates live beside the final clip
// while they are being finalized. They are never library entries, even when a
// scan catches them after an EBUSY/EPERM from the encoder process.
export function isRecordingTemporaryArtifact(filePath) {
  const name = path.basename(String(filePath));
  return /\.arc-(?:native|trim|source|original|editor)-/i.test(name);
}

export function sortRecordingClips(clips) {
  return [...(Array.isArray(clips) ? clips : [])].sort((a, b) => {
    const date = String(b?.createdAt ?? '').localeCompare(String(a?.createdAt ?? ''));
    return date || String(a?.fileName ?? '').localeCompare(String(b?.fileName ?? ''), undefined, { numeric: true, sensitivity: 'base' });
  });
}

function isJsonWhitespace(code) {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d;
}

/**
 * Consume complete JSON objects from Ascent's undelimited stdio stream.
 * The native transport has no newline framing, so this tracks strings and
 * nested braces and leaves incomplete trailing data for the next chunk.
 */
export function consumeAscentJsonObjects(previous, chunk, maxBytes = ASCENT_MAX_MESSAGE_BYTES) {
  let buffer = `${previous ?? ''}${chunk ?? ''}`;
  if (Buffer.byteLength(buffer, 'utf8') > maxBytes * 4) throw new Error('Ascent output buffer exceeded its safety bound');
  const objects = [];
  let start = -1;
  let depth = 0;
  let inString = false;
  let escaped = false;
  let cursor = 0;
  while (cursor < buffer.length) {
    const code = buffer.charCodeAt(cursor);
    if (start < 0) {
      if (code === 0x7b) { start = cursor; depth = 1; }
      else if (!isJsonWhitespace(code)) throw new Error('Unexpected bytes in Ascent JSON stream');
      cursor += 1;
      continue;
    }
    if (inString) {
      if (escaped) escaped = false;
      else if (code === 0x5c) escaped = true;
      else if (code === 0x22) inString = false;
    } else if (code === 0x22) inString = true;
    else if (code === 0x7b) depth += 1;
    else if (code === 0x7d) depth -= 1;
    cursor += 1;
    if (depth === 0) {
      const raw = buffer.slice(start, cursor);
      if (Buffer.byteLength(raw, 'utf8') > maxBytes) throw new Error('Ascent JSON message exceeded its safety bound');
      const value = JSON.parse(raw);
      if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Ascent message must be a JSON object');
      objects.push(value);
      start = -1;
      inString = false;
      escaped = false;
      while (cursor < buffer.length && isJsonWhitespace(buffer.charCodeAt(cursor))) cursor += 1;
    }
  }
  return { objects, remainder: start >= 0 ? buffer.slice(start) : '' };
}

export function isPathWithinRoot(rootPath, candidatePath, { allowRoot = false } = {}) {
  if (typeof rootPath !== 'string' || typeof candidatePath !== 'string') return false;
  const root = path.resolve(rootPath);
  const candidate = path.resolve(candidatePath);
  const rootKey = process.platform === 'win32' ? root.toLowerCase() : root;
  const candidateKey = process.platform === 'win32' ? candidate.toLowerCase() : candidate;
  if (allowRoot && candidateKey === rootKey) return true;
  const prefix = rootKey.endsWith(path.sep) ? rootKey : `${rootKey}${path.sep}`;
  return candidateKey.startsWith(prefix);
}

export function resolveRecordingRuntimeCandidates({ configuredPath, portableWrapperPath, resourcesPath, devPath, buildKind } = {}) {
  const candidates = [];
  if (configuredPath) candidates.push(path.resolve(configuredPath));
  // Packaged builds carry the native runtime as an Electron extraResource,
  // which is available beside app.asar for both installed and portable runs.
  if (resourcesPath) candidates.push(path.join(path.resolve(resourcesPath), RECORDING_RUNTIME_DIRECTORY));
  // Keep the sibling lookup for a portable wrapper launched from a checkout
  // or for older builds that staged the runtime beside the wrapper.
  if (portableWrapperPath) candidates.push(path.join(path.dirname(path.resolve(portableWrapperPath)), RECORDING_RUNTIME_DIRECTORY));
  if (devPath) candidates.push(path.join(path.resolve(devPath), RECORDING_RUNTIME_DIRECTORY));
  return [...new Set(candidates)];
}
