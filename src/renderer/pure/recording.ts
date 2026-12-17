// User-facing recording messages stay independent of the bundled runtime's
// internal product name.

import type { DeviceInfo, RecordingCaptureTarget, RecordingCaptureTargets, RecordingEncoderState, RecordingResolution, RecordingSettings, RecordingSettingsPatch, RecordingTargetUsage } from '../types.ts';

/** True only when the host reports the mock backend (health.backend === 'mock').
 *  A mock run has no capture runtime, recording hub actions, pill, toasts or
 *  media playback, so recording surfaces render an explicit unavailable state
 *  instead of starting work that can only fail. */
export function isMockHost(health: { backend?: string } | null | undefined): boolean {
  return health?.backend === 'mock';
}

// The one copy both recording surfaces (the page and the Advanced Overlay)
// show on a mock host. The media line matches the host's mock media 404 body
// exactly, so the UI never invents a different message for the same failure.
export const RECORDING_MOCK_UNAVAILABLE_TITLE = 'Recording is unavailable in mock mode';
export const RECORDING_MOCK_UNAVAILABLE_DETAIL = 'Recordings need the native recording runtime on a real host.';
export const RECORDING_MOCK_MEDIA_MESSAGE = 'Media playback is unavailable in mock mode';

export const RECORDING_BITRATE_RANGES = {
  default: { min: 4000, max: 8000, step: 100, default: 8000, label: '4,000–8,000 Kbps' },
  '480p': { min: 1500, max: 2500, step: 100, default: 2000, label: '1,500–2,500 Kbps' },
  '720p': { min: 2500, max: 5000, step: 100, default: 3500, label: '2,500–5,000 Kbps' },
  '900p': { min: 3500, max: 7000, step: 100, default: 5000, label: '3,500–7,000 Kbps' },
  '1080p': { min: 4000, max: 8000, step: 100, default: 6000, label: '4,000–8,000 Kbps' },
  '1440p': { min: 8000, max: 12000, step: 100, default: 10000, label: '8,000–12,000 Kbps' },
  '4k': { min: 15000, max: 50000, step: 500, default: 20000, label: '15,000–25,000+ Kbps' },
} as const;

export function recordingBitrateRange(resolution: string) {
  return RECORDING_BITRATE_RANGES[resolution as keyof typeof RECORDING_BITRATE_RANGES] ?? RECORDING_BITRATE_RANGES.default;
}

export function clampRecordingBitrate(value: number, resolution: string): number {
  const range = recordingBitrateRange(resolution);
  const numeric = Number.isFinite(value) ? Math.round(value) : range.default;
  const clamped = Math.min(range.max, Math.max(range.min, numeric));
  return Math.round(clamped / range.step) * range.step;
}

export function normalizeRecordingBitrate(value: number, fallback = 8000): number {
  return Number.isFinite(value) && value > 0 ? value : fallback;
}

export interface RecordingGpuEncoderRow {
  deviceKey: string | null;
  deviceName: string;
  encoderLabels: string[];
}

export const RECORDING_GPU_ENCODER_SELECTION_PREFIX = 'arc-gpu-encoder:v1:';
const RECORDING_ENCODER_SELECTION_MAX_LENGTH = 128;
// Bundled obs-qsvonevpl frame encoders, registered under ids the Ascent
// recorder host accepts (its allowlist is prefix-based).
const PLUGIN_QSV_ENCODER_IDS = [
  'obs_qsv11_vpl_av1', 'obs_qsv11_vpl_hevc', 'obs_qsv11_vpl_h264',
] as const;
// Built-in QSV fallback, shown only when no plugin encoder is usable.
const LEGACY_QSV_ENCODER_IDS = ['obs_qsv11_av1', 'obs_qsv11_hevc', 'obs_qsv11_v2'] as const;
const ALL_QSV_ENCODER_IDS = [...PLUGIN_QSV_ENCODER_IDS, ...LEGACY_QSV_ENCODER_IDS] as const;
const RECORDING_QSV_ENCODER_LABELS: Record<string, string> = {
  obs_qsv11_vpl_av1: 'AV1 (oneVPL)',
  obs_qsv11_vpl_hevc: 'HEVC (oneVPL)',
  obs_qsv11_vpl_h264: 'H264 (oneVPL)',
  obs_qsv_vpl_av1_tex: 'AV1 Tex',
  obs_qsv_vpl_hevc_tex: 'HEVC Tex',
  obs_qsv_vpl_h264_tex: 'H264 Tex',
  obs_qsv_vpl_av1: 'AV1',
  obs_qsv_vpl_hevc: 'HEVC',
  obs_qsv_vpl_h264: 'H264',
  obs_qsv11_av1: 'AV1',
  obs_qsv11_hevc: 'HEVC',
  obs_qsv11_v2: 'H264',
};

function isKnownQsvEncoderId(id: string): boolean {
  return (ALL_QSV_ENCODER_IDS as readonly string[]).includes(id);
}

/** The Intel encoder set shown for the current runtime: the bundled oneVPL
 *  frame encoders that the recorder host accepts, then the built-in QSV
 *  encoders as the default/fallback. */
function activeQsvEncoderIds(encoders: readonly RecordingEncoderLike[]): readonly string[] {
  const usable = (Array.isArray(encoders) ? encoders : []).filter(encoderIsUsable);
  const pluginIds = PLUGIN_QSV_ENCODER_IDS.filter((id) => usable.some((encoder) => encoder.type === id));
  return [...pluginIds, ...LEGACY_QSV_ENCODER_IDS];
}

/** Return true for the generic QSV choices that are only a fallback when no
 * physical Intel GPU encoder can be identified. */
export function recordingEncoderIdIsGlobal(id: string): boolean {
  return isKnownQsvEncoderId(String(id ?? '').trim());
}

/** True when the encoder id is an AV1 variant (CQP range is 63, not 51). */
export function recordingEncoderCodecIsAv1(id: string | null | undefined): boolean {
  const normalized = String(id ?? '').trim();
  return normalized === 'obs_qsv11_av1'
    || normalized === 'obs_qsv11_vpl_av1'
    || normalized === 'obs_qsv_vpl_av1'
    || normalized === 'obs_qsv_vpl_av1_tex';
}

/**
 * Map a legacy global QSV choice to the first matching physical GPU choice
 * once the adapter inventory is known. The runtime still receives the same
 * codec, but the persisted selection now carries the stable adapter identity
 * required by the dedicated-card menu.
 */
export function recordingPhysicalSelectionForId(
  id: string,
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): string | null {
  if (!recordingEncoderIdIsGlobal(id)) return null;
  // Persisted oneVPL ids from earlier builds resolve to their built-in QSV
  // equivalent, since the recorder host only starts the built-in ids.
  const BUILTIN_FOR_PLUGIN: Record<string, string> = {
    obs_qsv_vpl_av1_tex: 'obs_qsv11_av1',
    obs_qsv_vpl_av1: 'obs_qsv11_av1',
    obs_qsv_vpl_hevc_tex: 'obs_qsv11_hevc',
    obs_qsv_vpl_hevc: 'obs_qsv11_hevc',
    obs_qsv_vpl_h264_tex: 'obs_qsv11_v2',
    obs_qsv_vpl_h264: 'obs_qsv11_v2',
  };
  const normalized = BUILTIN_FOR_PLUGIN[String(id ?? '').trim()] ?? String(id ?? '').trim();
  const codecLabel = RECORDING_QSV_ENCODER_LABELS[normalized]?.replace(/^Intel\s+/i, '');
  if (!codecLabel) return null;
  return recordingGpuEncoderOptions(devices, encoders)
    .find(([, label]) => label.includes(` ${codecLabel}`))?.[0] ?? null;
}

export interface RecordingAdapterBdf {
  domain: number;
  bus: number;
  device: number;
  function: number;
}

export interface RecordingAdapterTarget {
  deviceKey?: string;
  bdf?: RecordingAdapterBdf;
  luid?: string;
}

export interface RecordingEncoderSelection {
  codec: string;
  target: RecordingAdapterTarget;
  deviceName?: string;
}

type RecordingGpuLike = Pick<DeviceInfo, 'name' | 'pciVendorId' | 'gpuVendor' | 'deviceKey'> & {
  bdf?: Partial<RecordingAdapterBdf> | null;
  osController?: { luid?: unknown } | null;
  osLuid?: unknown;
  luid?: unknown;
  adapterLuid?: unknown;
  utilizationLuid?: unknown;
};
type RecordingEncoderLike = Pick<RecordingEncoderState, 'type' | 'description' | 'probeValid' | 'startTested' | 'startSupported'> & {
  deviceKey?: string | null;
  deviceName?: string | null;
  adapterName?: string | null;
  gpuName?: string | null;
};

type RecordingEncoderNameLike = Pick<RecordingEncoderState, 'type' | 'description'>;

function cleanEncoderName(value: unknown): string | null {
  const cleaned = String(value ?? '')
    .replace(/\s*[—–-]\s*(?:loading|checking|legacy|unavailable|saved)\b.*$/i, '')
    .replace(/\s*\((?:loading|checking|legacy|unavailable|saved)\)\s*$/i, '')
    .replace(/\s+(?:loading|checking|legacy|unavailable|saved)\b.*$/i, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned || /^(?:loading|checking|legacy|unavailable|saved)\b/i.test(cleaned)) return null;
  if (/\b(?:loading|checking)\b.*\b(?:encoder|availability)\b/i.test(cleaned)) return null;
  return cleaned;
}

/** Resolve an encoder payload to a display name without exposing probe state. */
export function recordingEncoderName(encoder: RecordingEncoderNameLike): string | null {
  const type = String(encoder?.type ?? '').trim();
  const description = String(encoder?.description ?? '').trim();
  const known = RECORDING_QSV_ENCODER_LABELS[type];
  if (known) return known;

  const source = `${type} ${description}`.toLowerCase();
  const intel = source.includes('quick sync') || source.includes('qsv') || source.includes('intel');
  if (source.includes('av1')) return intel ? 'Intel AV1' : 'AV1';
  if (source.includes('hevc') || source.includes('h.265') || source.includes('h265')) return intel ? 'Intel HEVC' : 'HEVC';
  if (source.includes('h264') || source.includes('h.264') || source.includes('avc')) return intel ? 'Intel H264' : 'H264';
  const fallback = cleanEncoderName(description);
  return fallback && fallback.toLowerCase() !== type.toLowerCase() ? fallback : null;
}

/** Resolve a persisted encoder id to a clean name, including during probing. */
export function recordingEncoderNameForId(
  id: string,
  encoders: readonly RecordingEncoderNameLike[] = [],
): string | null {
  const normalized = String(id ?? '').trim();
  if (!normalized) return null;
  const runtimeEncoder = encoders.find((encoder) => encoder?.type === normalized);
  return runtimeEncoder
    ? recordingEncoderName(runtimeEncoder)
    : RECORDING_QSV_ENCODER_LABELS[normalized] ?? null;
}

/** Return only actual, usable global encoder choices with name-only labels. */
export function recordingGlobalEncoderOptions(
  encoders: readonly RecordingEncoderLike[] = [],
): Array<[string, string]> {
  return activeQsvEncoderIds(encoders).flatMap((id) => {
    const encoder = encoders.find((candidate) => candidate?.type === id);
    if (!encoder || !encoderIsUsable(encoder)) return [];
    const label = recordingEncoderName(encoder);
    return label ? [[id, label] as [string, string]] : [];
  });
}

function encoderInventoryLabel(encoder: RecordingEncoderLike): string {
  const source = `${encoder.type} ${encoder.description}`.toLowerCase();
  if (source.includes('av1')) return 'AV1';
  if (source.includes('hevc') || source.includes('h.265') || source.includes('h265')) return 'HEVC';
  if (source.includes('h264') || source.includes('h.264') || source.includes('avc') || encoder.type === 'obs_qsv11_v2') return 'H.264';
  return recordingEncoderName(encoder)?.replace(/^Intel\s+/i, '').replace(/^H264$/, 'H.264') ?? '';
}

function encoderIsUsable(encoder: RecordingEncoderLike): boolean {
  if (!encoder?.type || encoder.probeValid === false) return false;
  return !(encoder.startTested === true && encoder.startSupported !== true);
}

function integerOf(value: unknown): number | null {
  if (typeof value === 'string' && !value.trim()) return null;
  const number = typeof value === 'number' ? value : Number(value);
  return Number.isSafeInteger(number) ? number : null;
}

function luidPartOf(value: unknown): number | null {
  if (typeof value === 'bigint') {
    const number = Number(value);
    return Number.isSafeInteger(number) ? number : null;
  }
  if (typeof value === 'number') return Number.isSafeInteger(value) ? value : null;
  if (typeof value !== 'string') return null;
  const text = value.trim();
  if (!/^-?(?:0x)?[0-9a-f]+$/i.test(text)) return null;
  const base = /^-?0x/i.test(text) || /[a-f]/i.test(text) ? 16 : 10;
  const number = Number.parseInt(text, base);
  return Number.isSafeInteger(number) ? number : null;
}

function formatLuidOf(low: unknown, high: unknown): string | null {
  const lowPart = luidPartOf(low);
  const highPart = luidPartOf(high);
  if (lowPart === null || highPart === null) return null;
  const hex = (part: number) => `0x${(part >>> 0).toString(16).padStart(8, '0').toUpperCase()}`;
  return `${hex(highPart)}:${hex(lowPart)}`;
}

/** Normalize a DXGI LUID to Ascent's hex pair, or null when malformed.
 *  A bare number/string is not a LUID and is never coerced into one. */
function luidOf(value: unknown): string | null {
  if (typeof value === 'string') {
    const match = value.trim().match(/^(-?(?:0x)?[0-9a-f]+):(-?(?:0x)?[0-9a-f]+)$/i);
    return match ? formatLuidOf(match[2], match[1]) : null;
  }
  if (Array.isArray(value) && value.length >= 2) return formatLuidOf(value[0], value[1]);
  if (!value || typeof value !== 'object') return null;
  const record = value as Record<string, unknown>;
  const low = record.low ?? record.LowPart ?? record.lowPart;
  const high = record.high ?? record.HighPart ?? record.highPart;
  if (low === undefined || high === undefined) return null;
  return formatLuidOf(low, high);
}

/** Unified LUID precedence: first normalizable candidate wins, malformed
 *  values are skipped. OS-only adapters may only carry utilizationLuid. */
function deviceLuidOf(device: RecordingGpuLike): string | null {
  const candidates: unknown[] = [
    device?.osLuid,
    device?.osController?.luid,
    device?.luid,
    device?.adapterLuid,
    device?.utilizationLuid,
  ];
  for (const candidate of candidates) {
    const luid = luidOf(candidate);
    if (luid) return luid;
  }
  return null;
}

function bdfOf(value: RecordingGpuLike['bdf'] | readonly unknown[]): RecordingAdapterBdf | null {
  if (!value) return null;
  const source = (Array.isArray(value)
    ? { domain: value[0], bus: value[1], device: value[2], function: value[3] }
    : value) as Partial<RecordingAdapterBdf>;
  const domain = integerOf(source.domain) ?? 0;
  const bus = integerOf(source.bus);
  const device = integerOf(source.device);
  const func = integerOf(source.function);
  if (bus === null || device === null || func === null || domain < 0 || bus < 0 || device < 0 || func < 0) return null;
  return { domain, bus, device, function: func };
}

export function recordingAdapterTargetOf(device: RecordingGpuLike): RecordingAdapterTarget | null {
  const target: RecordingAdapterTarget = {};
  const deviceKey = typeof device?.deviceKey === 'string' && device.deviceKey.trim() ? device.deviceKey.trim() : null;
  if (deviceKey) target.deviceKey = deviceKey;
  const bdf = bdfOf(device?.bdf);
  if (bdf) target.bdf = bdf;
  const luid = deviceLuidOf(device);
  if (luid) target.luid = luid;
  return Object.keys(target).length ? target : null;
}

function normalizedTarget(value: unknown): RecordingAdapterTarget | null {
  if (!value || typeof value !== 'object') return null;
  const target = value as Record<string, unknown>;
  const deviceKey = typeof target.deviceKey === 'string' && target.deviceKey.trim() ? target.deviceKey.trim() : undefined;
  const bdfValue = target.bdf && typeof target.bdf === 'object' ? target.bdf as RecordingGpuLike['bdf'] | readonly unknown[] : null;
  const bdf = bdfOf(bdfValue);
  const luid = luidOf(target.luid) ?? undefined;
  if (!deviceKey && !bdf && !luid) return null;
  return {
    ...(deviceKey ? { deviceKey } : {}),
    ...(bdf ? { bdf } : {}),
    ...(luid ? { luid } : {}),
  };
}

function compactTargetOf(target: RecordingAdapterTarget): Record<string, unknown> {
  // The runtime resolves encoder hardware through the DXGI LUID, so a LUID
  // pins the adapter on its own. Without one, keep BOTH app-side identity
  // fields (deviceKey and BDF) for start-time inventory resolution instead
  // of reducing the choice to a BDF alone; the start path resolves that
  // evidence to a LUID and never sends a BDF-only target to the runtime.
  if (target.luid) return { l: target.luid };
  const compact: Record<string, unknown> = {};
  if (target.deviceKey) compact.k = target.deviceKey;
  if (target.bdf) compact.b = [target.bdf.domain, target.bdf.bus, target.bdf.device, target.bdf.function];
  return compact;
}

function base64UrlEncode(value: string): string {
  const bytes = new TextEncoder().encode(value);
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function base64UrlDecode(value: string): string {
  const padded = value.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - value.length % 4) % 4);
  const binary = atob(padded);
  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}

export function encodeRecordingEncoderSelection(codec: string, device: RecordingGpuLike): string | null {
  if (!isKnownQsvEncoderId(codec)) return null;
  const target = recordingAdapterTargetOf(device);
  if (!target) return null;
  const encoded = `${RECORDING_GPU_ENCODER_SELECTION_PREFIX}${base64UrlEncode(JSON.stringify({ c: codec, ...compactTargetOf(target) }))}`;
  return encoded.length <= RECORDING_ENCODER_SELECTION_MAX_LENGTH ? encoded : null;
}

export function parseRecordingEncoderSelection(value: string): RecordingEncoderSelection | null {
  if (typeof value !== 'string' || !value.startsWith(RECORDING_GPU_ENCODER_SELECTION_PREFIX)) return null;
  try {
    const encoded = value.slice(RECORDING_GPU_ENCODER_SELECTION_PREFIX.length);
    let parsed: unknown;
    try {
      parsed = JSON.parse(base64UrlDecode(encoded));
    } catch {
      // Accept the first development-format IDs as a migration courtesy.
      parsed = JSON.parse(decodeURIComponent(encoded));
    }
    if (!parsed || typeof parsed !== 'object') return null;
    const record = parsed as Record<string, unknown>;
    const codec = typeof record.codec === 'string' ? record.codec : record.c;
    if (typeof codec !== 'string' || !isKnownQsvEncoderId(codec)) return null;
    const compactTarget = record.target ?? {
      ...(typeof record.k === 'string' ? { deviceKey: record.k } : {}),
      ...(Array.isArray(record.b) ? { bdf: record.b } : {}),
      ...(record.l !== undefined ? { luid: record.l } : {}),
    };
    const target = normalizedTarget(compactTarget);
    if (!target) return null;
    const deviceName = typeof record.deviceName === 'string' && record.deviceName.trim() ? record.deviceName.trim() : undefined;
    return { codec, target, ...(deviceName ? { deviceName } : {}) };
  } catch {
    return null;
  }
}

function encoderShortLabel(encoder: RecordingEncoderLike): string | null {
  const known = RECORDING_QSV_ENCODER_LABELS[encoder.type];
  if (known) return known.replace(/^Intel\s+/i, '');
  const source = `${encoder.type} ${encoder.description}`.toLowerCase();
  if (source.includes('av1')) return 'AV1';
  if (source.includes('hevc') || source.includes('h.265') || source.includes('h265')) return 'HEVC';
  if (source.includes('h264') || source.includes('h.264') || source.includes('avc')) return 'H264';
  return null;
}

function deviceShortLabel(device: RecordingGpuLike): string {
  const name = String(device?.name ?? '').trim();
  const sku = name.match(/\b[AB]\d{3}\b/i)?.[0];
  if (sku) return sku.toUpperCase();
  const compact = name
    .replace(/Intel\s*\(R\)|Intel\s+/gi, '')
    .replace(/\(TM\)/gi, '')
    .replace(/Graphics?/gi, '')
    .replace(/\b\d+\s*GB\s+GDDR\w+\b/gi, '')
    .replace(/\s+/g, ' ')
    .trim();
  return compact || 'GPU';
}

export function recordingGpuEncoderOptions(
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): Array<[string, string]> {
  const usable = (Array.isArray(encoders) ? encoders : [])
    .filter(encoderIsUsable)
    .filter((encoder) => isKnownQsvEncoderId(encoder.type));
  const gpuDevices = (Array.isArray(devices) ? devices : [])
    .filter(intelGpu)
    .map((device) => ({ device, target: recordingAdapterTargetOf(device) }))
    .filter((entry): entry is { device: RecordingGpuLike; target: RecordingAdapterTarget } => Boolean(entry.target));
  const annotated = usable.map((encoder) => ({ encoder, metadata: metadataOf(encoder) }));
  const options: Array<[string, string]> = [];

  for (const encoderId of activeQsvEncoderIds(encoders)) {
    const codec = usable.find((encoder) => encoder.type === encoderId);
    if (!codec) continue;
    const codecLabel = encoderShortLabel(codec);
    if (!codecLabel) continue;
    const codecEntries = annotated.filter(({ encoder }) => encoder.type === encoderId);
    const hasCodecMetadata = codecEntries.some(({ metadata }) => metadata.key || metadata.name);
    const hasUnboundCodecEntry = codecEntries.some(({ metadata }) => !metadata.key && !metadata.name);
    for (const { device, target } of gpuDevices) {
      const matchingMetadata = codecEntries.find(({ metadata }) =>
        ((metadata.key && device.deviceKey && metadata.key === device.deviceKey)
          || (metadata.name && metadata.name.toLowerCase() === String(device.name ?? '').toLowerCase())));
      if (hasCodecMetadata && !hasUnboundCodecEntry && !matchingMetadata) continue;
      const id = encodeRecordingEncoderSelection(encoderId, device);
      if (id) options.push([id, `${deviceShortLabel(device)} ${codecLabel}`]);
    }
  }
  return options;
}

/** Resolve a saved physical selection to a clean label even during a reload. */
export function recordingEncoderSelectionLabel(
  id: string,
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): string | null {
  const concrete = recordingGpuEncoderOptions(devices, encoders).find(([optionId]) => optionId === id);
  if (concrete) return concrete[1];
  const selection = parseRecordingEncoderSelection(id);
  if (!selection) return null;
  const matchingDevice = devices.find((device) => {
    const target = recordingAdapterTargetOf(device);
    if (!target) return false;
    if (selection.target.deviceKey && target.deviceKey) return selection.target.deviceKey === target.deviceKey;
    if (selection.target.bdf && target.bdf) return JSON.stringify(selection.target.bdf) === JSON.stringify(target.bdf);
    return Boolean(selection.target.luid && target.luid && selection.target.luid === target.luid);
  });
  const name = matchingDevice?.name ?? selection.deviceName ?? 'GPU';
  const sku = name.match(/\b[AB]\d{3}\b/i)?.[0]?.toUpperCase();
  const codec = RECORDING_QSV_ENCODER_LABELS[selection.codec]?.replace(/^Intel\s+/i, '') ?? 'AV1';
  return `${sku ?? name} ${codec}`;
}

function intelGpu(device: RecordingGpuLike): boolean {
  const vendor = `${device?.gpuVendor ?? ''}`.toLowerCase();
  const pciVendor = String(device?.pciVendorId ?? '').replace(/^0x/i, '').toLowerCase();
  return vendor.includes('intel') || pciVendor.slice(-4) === '8086'
    || /\b(?:arc|iris|uhd)\b/i.test(device?.name ?? '');
}

function metadataOf(encoder: RecordingEncoderLike): { key: string | null; name: string | null } {
  const key = [encoder.deviceKey].find((value) => typeof value === 'string' && value.trim()) ?? null;
  const name = [encoder.deviceName, encoder.adapterName, encoder.gpuName]
    .find((value) => typeof value === 'string' && value.trim()) ?? null;
  return { key: key ? key.trim() : null, name: name ? name.trim() : null };
}

function metadataMatchesDevice(metadata: { key: string | null; name: string | null }, device: RecordingGpuLike): boolean {
  if (metadata.key && device.deviceKey) return metadata.key === device.deviceKey;
  if (metadata.name) return metadata.name.toLowerCase() === String(device.name ?? '').toLowerCase();
  return false;
}

function encoderLabelsForDevice(
  annotated: Array<{ encoder: RecordingEncoderLike; metadata: { key: string | null; name: string | null } }>,
  device: RecordingGpuLike,
): string[] {
  const labels: string[] = [];
  for (const encoderType of [...new Set(annotated.map(({ encoder }) => encoder.type))]) {
    const codecEntries = annotated.filter(({ encoder }) => encoder.type === encoderType);
    const hasCodecMetadata = codecEntries.some(({ metadata }) => metadata.key || metadata.name);
    const hasUnboundCodecEntry = codecEntries.some(({ metadata }) => !metadata.key && !metadata.name);
    if (hasCodecMetadata && !hasUnboundCodecEntry
      && !codecEntries.some(({ metadata }) => metadataMatchesDevice(metadata, device))) continue;
    labels.push(...codecEntries.map(({ encoder }) => encoderInventoryLabel(encoder)));
  }
  return [...new Set(labels)].filter(Boolean);
}

/**
 * Build the recording page's adapter/codec inventory from stable GPU rows.
 * The current QSV runtime may expose codec support without an adapter field;
 * in that case every enumerated Intel GPU gets the verified codec list. This
 * keeps a multi-GPU machine honest without pretending that the runtime has a
 * per-adapter start selector when it does not.
 */
export function recordingGpuEncoderRows(
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): RecordingGpuEncoderRow[] {
  const usable = (Array.isArray(encoders) ? encoders : []).filter(encoderIsUsable);
  const labels = [...new Set(usable.map(encoderInventoryLabel).filter(Boolean))];
  if (!labels.length) return [];

  const gpuDevices = (Array.isArray(devices) ? devices : []).filter(intelGpu);
  const annotated = usable.map((encoder) => ({ encoder, metadata: metadataOf(encoder) }));
  const rows: RecordingGpuEncoderRow[] = [];

  for (const device of gpuDevices) {
    const uniqueLabels = encoderLabelsForDevice(annotated, device);
    if (uniqueLabels.length) rows.push({ deviceKey: device.deviceKey ?? null, deviceName: device.name, encoderLabels: uniqueLabels });
  }

  // Preserve an adapter-labelled runtime entry even when Windows inventory
  // could not join it. It is still more useful than silently dropping it.
  for (const { encoder, metadata } of annotated) {
    if (!metadata.key && !metadata.name) continue;
    if (gpuDevices.some((device) => metadataMatchesDevice(metadata, device))) continue;
    const label = encoderInventoryLabel(encoder);
    if (label) rows.push({ deviceKey: metadata.key, deviceName: metadata.name ?? 'Detected GPU', encoderLabels: [label] });
  }

  // A non-Intel runtime entry is unusual for this QSV-only capture path, but
  // keep the capability visible instead of hiding it when the OS inventory is
  // temporarily unavailable.
  return rows.length ? rows : [{ deviceKey: null, deviceName: 'Detected GPU', encoderLabels: labels }];
}

function isGenericRecordingErrorDetail(message: string): boolean {
  const normalized = message.trim().toLowerCase();
  return normalized === ''
    || ['error', 'failed', 'failure', 'command failed', 'ascent command failed', 'recording failed',
      'recording engine command failed', 'engine error', 'unknown error', 'unknown'].includes(normalized);
}

export function recordingMessage(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  const cleaned = message.replace(/ascent(?:-obs)?/gi, 'recording engine');
  const rawCode = (error as { code?: unknown } | null)?.code;
  const code = typeof rawCode === 'number' && Number.isFinite(rawCode)
    ? Math.trunc(rawCode)
    : typeof rawCode === 'string' && /^-?\d+$/.test(rawCode.trim())
      ? Number.parseInt(rawCode.trim(), 10)
      : null;
  if (code !== null && isGenericRecordingErrorDetail(cleaned)) {
    return `Recording failed (engine error ${code})`;
  }
  return cleaned;
}

// ---------------------------------------------------------------------------
// Shared Recording page / advanced-overlay quick-settings helpers.
// Both surfaces render the same settings through different presentations
// (CSS classes and grouped-vs-flat dropdowns), so settings cloning, option
// construction, and preset lists live here once. Where the surfaces had
// drifted, the Recording page is canonical: capture-target groups keep the
// primary-display resolution and saved-target fallback, and converting a
// selected key back into a target keeps executablePath/windowClass.
// ---------------------------------------------------------------------------

export function cloneRecordingSettings(value: RecordingSettings): RecordingSettings {
  return {
    ...value,
    keyframeIntervalSec: normalizeKeyframeIntervalSec(value.keyframeIntervalSec),
    targetUsage: normalizeTargetUsage(value.targetUsage),
    bFrames: normalizeBFrames(value.bFrames),
    audio: {
      ...value.audio,
      microphone: { ...value.audio.microphone },
      system: { ...value.audio.system },
      customProcesses: [...value.audio.customProcesses],
    },
    hotkeys: { ...value.hotkeys },
    captureTarget: { ...value.captureTarget },
  };
}

export function mergeRecordingSettings(base: RecordingSettings, patch: RecordingSettingsPatch): RecordingSettings {
  const audioPatch = patch.audio;
  return {
    ...base,
    ...patch,
    audio: {
      ...base.audio,
      ...(audioPatch ?? {}),
      microphone: { ...base.audio.microphone, ...(audioPatch?.microphone ?? {}) },
      system: { ...base.audio.system, ...(audioPatch?.system ?? {}) },
      customProcesses: audioPatch?.customProcesses ? [...audioPatch.customProcesses] : [...base.audio.customProcesses],
    },
    hotkeys: { ...base.hotkeys, ...(patch.hotkeys ?? {}) },
    captureTarget: { ...base.captureTarget, ...(patch.captureTarget ?? {}) },
    // Explicit null (Auto) in the patch wins over base; an absent/undefined
    // patch field keeps base. Either way the result is validated, so a
    // missing or out-of-range value on both sides normalizes to Auto (null).
    keyframeIntervalSec: normalizeKeyframeIntervalSec(
      patch.keyframeIntervalSec !== undefined ? patch.keyframeIntervalSec : base.keyframeIntervalSec,
    ),
    targetUsage: normalizeTargetUsage(
      patch.targetUsage !== undefined ? patch.targetUsage : base.targetUsage,
    ),
    bFrames: normalizeBFrames(patch.bFrames !== undefined ? patch.bFrames : base.bFrames),
  } as RecordingSettings;
}

export const RECORDING_RESOLUTION_OPTIONS: Array<[RecordingResolution, string]> = [
  ['default', 'Auto (source)'],
  ['480p', '480p'],
  ['720p', '720p'],
  ['900p', '900p'],
  ['1080p', '1080p'],
  ['1440p', '1440p'],
  ['4k', '4K'],
];

export function recordingResolutionLabel(resolution: string): string {
  return RECORDING_RESOLUTION_OPTIONS.find(([id]) => id === resolution)?.[1] ?? resolution;
}

export const RECORDING_FPS_PRESETS: readonly number[] = [30, 60, 120];
export const RECORDING_FPS_MIN = 1;
export const RECORDING_FPS_MAX = 360;

export function clampRecordingFps(value: number): number {
  return Math.min(RECORDING_FPS_MAX, Math.max(RECORDING_FPS_MIN, Math.round(value)));
}

/** Intel QSV keyframe intervals offered in the Quality panel. 1s/2s keep
 *  the established per-codec defaults selectable explicitly; 4s/6s trade
 *  seeking granularity for compression on local recordings. */
export const RECORDING_KEYFRAME_INTERVAL_SEC_VALUES = [1, 2, 4, 6] as const;
export const RECORDING_BFRAMES_VALUES = [0, 1, 2, 3] as const;
export const RECORDING_TARGET_USAGE_VALUES: readonly RecordingTargetUsage[] = ['quality', 'balanced', 'speed'];

/** Auto (null) for any missing/invalid keyframe interval; only 1, 2, 4, 6 pass. */
export function normalizeKeyframeIntervalSec(value: unknown): number | null {
  return typeof value === 'number' && (RECORDING_KEYFRAME_INTERVAL_SEC_VALUES as readonly number[]).includes(value)
    ? value
    : null;
}

/** Auto (null) for any missing/invalid target usage; only 'quality', 'balanced', 'speed' pass. */
export function normalizeTargetUsage(value: unknown): RecordingTargetUsage | null {
  return (RECORDING_TARGET_USAGE_VALUES as readonly unknown[]).includes(value)
    ? value as RecordingTargetUsage
    : null;
}

/** Auto (null) for any missing/invalid B-frame count; only integers 0-3 pass. */
export function normalizeBFrames(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && (RECORDING_BFRAMES_VALUES as readonly number[]).includes(value)
    ? value
    : null;
}

/** Keyframe options for the shared dropdown; 'auto' maps to null (Auto). */
export function recordingKeyframeIntervalSecOptions(): Array<[string, string]> {
  return [['auto', 'Auto'], ...RECORDING_KEYFRAME_INTERVAL_SEC_VALUES.map((value) => [String(value), `${value}s`] as [string, string])];
}

/** B-frame options for the shared dropdown; 'auto' maps to null (Auto). */
export function recordingBFramesOptions(): Array<[string, string]> {
  return [['auto', 'Auto'], ...RECORDING_BFRAMES_VALUES.map((value) => [String(value), String(value)] as [string, string])];
}

/** Target-usage options for the shared dropdown; 'auto' maps to null (Auto). */
export function recordingTargetUsageOptions(): Array<[string, string]> {
  return [['auto', 'Auto'], ['quality', 'Quality'], ['balanced', 'Balanced'], ['speed', 'Speed']];
}

/**
 * True when the selected encoder is an Intel QSV encoder: an explicit
 * obs_qsv / obs_qsv11 id (including a physical arc-gpu-encoder selection
 * whose codec is one), or Automatic while the runtime inventory reports a
 * usable QSV encoder. Software/unknown encoders return false.
 */
export function recordingEncoderIsIntelQsv(
  selectedId: string,
  encoders: readonly RecordingEncoderLike[] = [],
): boolean {
  const codec = parseRecordingEncoderSelection(selectedId)?.codec ?? String(selectedId ?? '').trim();
  if (codec.startsWith('obs_qsv')) return true;
  if (codec !== 'automatic') return false;
  return (Array.isArray(encoders) ? encoders : []).some(
    (encoder) => encoderIsUsable(encoder) && String(encoder?.type ?? '').startsWith('obs_qsv'),
  );
}

/** Preset frame-rate options, keeping a non-preset current value selectable. */
export function recordingFpsOptions(currentFps: number): Array<[string, string]> {
  const options: Array<[string, string]> = RECORDING_FPS_PRESETS.map((fps) => [String(fps), `${fps} FPS`]);
  if (!RECORDING_FPS_PRESETS.includes(currentFps)) options.push([String(currentFps), `${currentFps} FPS (custom)`]);
  return options;
}

export function recordingSelectedEncoderLabel(
  id: string,
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): string {
  const effectiveId = recordingPhysicalSelectionForId(id, devices, encoders) ?? id;
  if (effectiveId === 'automatic') return 'Automatic';
  const selectionLabel = recordingEncoderSelectionLabel(effectiveId, devices, encoders);
  if (selectionLabel) return selectionLabel;
  return recordingEncoderNameForId(effectiveId, encoders) ?? 'Automatic';
}

/** Encoder select options: Automatic, physical GPU choices when known,
 *  otherwise the global QSV fallbacks, plus the saved choice when detached. */
export function recordingEncoderSelectOptions(
  selectedId: string,
  devices: RecordingGpuLike[] = [],
  encoders: RecordingEncoderLike[] = [],
): Array<[string, string]> {
  const options: Array<[string, string]> = [['automatic', 'Automatic']];
  const concrete = recordingGpuEncoderOptions(devices, encoders);
  const effectiveSelectedId = recordingPhysicalSelectionForId(selectedId, devices, encoders) ?? selectedId;
  const addOption = (option: [string, string]): void => {
    if (!options.some(([id]) => id === option[0])) options.push(option);
  };
  concrete.forEach(addOption);
  if (!concrete.length) {
    for (const option of recordingGlobalEncoderOptions(encoders)) {
      addOption(option);
    }
  }
  if (effectiveSelectedId && !options.some(([id]) => id === effectiveSelectedId) && !recordingEncoderIdIsGlobal(effectiveSelectedId)) {
    const label = recordingSelectedEncoderLabel(effectiveSelectedId, devices, encoders);
    if (label !== 'Automatic') addOption([effectiveSelectedId, label]);
  }
  return options;
}

export function recordingCaptureTargetKey(target: RecordingCaptureTarget): string {
  return target.type === 'window' ? `window:${target.windowHandle}` : `display:${target.displayId}`;
}

export function recordingCaptureTargetFromKey(
  key: string,
  targets: RecordingCaptureTargets,
): RecordingCaptureTarget | null {
  if (key.startsWith('window:')) {
    const windowHandle = Number(key.slice('window:'.length));
    const window = targets.windows.find((item) => item.handle === windowHandle);
    if (!windowHandle || !window) return null;
    return {
      type: 'window',
      displayId: 'primary',
      windowHandle,
      processName: window.processName,
      executablePath: window.executablePath ?? '',
      windowTitle: window.title,
      windowClass: window.windowClass ?? '',
    };
  }
  if (key.startsWith('display:')) {
    const displayId = key.slice('display:'.length);
    if (!displayId) return null;
    return { type: 'display', displayId, windowHandle: 0, processName: '', executablePath: '', windowTitle: '', windowClass: '' };
  }
  return null;
}

export type RecordingCaptureTargetOptionGroup = [string, Array<[string, string]>];

export function recordingCaptureTargetOptionGroups(
  selected: RecordingCaptureTarget,
  targets: RecordingCaptureTargets,
): Array<RecordingCaptureTargetOptionGroup> {
  const displays: Array<[string, string]> = targets.displays
    .slice()
    .sort((a, b) => Number(b.primary) - Number(a.primary) || a.label.localeCompare(b.label))
    .map((display) => [
      `display:${display.id}`,
      `${display.primary ? 'Primary display' : display.label}${display.hdr ? ' · HDR' : ''}`,
    ]);
  if (!displays.length) displays.push(['display:primary', 'Primary display']);

  const programs: Array<[string, string]> = targets.windows
    .slice()
    .sort((a, b) => a.title.localeCompare(b.title) || a.processName.localeCompare(b.processName))
    .map((window) => [
      `window:${window.handle}`,
      `${window.title || 'Untitled window'} · ${window.processName || 'Window'}`,
    ]);

  const selectedKey = recordingCaptureTargetKey(selected);
  const selectedGroup = selected.type === 'window' ? programs : displays;
  const selectedDisplayIsAvailable = selected.type === 'display'
    && (selected.displayId === 'primary'
      ? targets.displays.length > 0
      : targets.displays.some((display) => display.id === selected.displayId));
  const selectedIsAvailable = selected.type === 'window'
    ? selectedGroup.some(([key]) => key === selectedKey)
    : selectedDisplayIsAvailable;
  if (!selectedIsAvailable) {
    selectedGroup.push([selectedKey, selected.type === 'window'
      ? `${selected.windowTitle || 'Selected window'} (saved)`
      : `${selected.displayId} (saved)`]);
  }
  const groups: Array<RecordingCaptureTargetOptionGroup> = [['Displays', displays]];
  if (programs.length) groups.push(['Programs', programs]);
  return groups;
}

export function recordingCaptureTargetControlKey(
  target: RecordingCaptureTarget,
  targets: RecordingCaptureTargets,
): string {
  if (target.type !== 'display' || target.displayId !== 'primary') return recordingCaptureTargetKey(target);
  const primary = targets.displays.find((display) => display.primary) ?? targets.displays[0];
  return primary ? `display:${primary.id}` : 'display:primary';
}
