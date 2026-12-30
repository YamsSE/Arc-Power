// PCIe link formatting and identity join (pure, DOM-free).
//
// The link comes from OS devnode properties on the sysinfo videoControllers
// rows. Current and maximum remain separate values; the maximum is retained
// only for validation and is never surfaced in the UI. The shown current value
// is the last system-info snapshot, not an instantaneous read.
import type {
  PcieCheckBdf, PcieCheckKind, PcieCheckReply, PcieCheckRequest, PcieCheckSpeed,
  PcieCheckStatus, PcieCheckTarget, VideoControllerInfo,
} from '../types.ts';

/** One controller's negotiated PCIe link (current and optional maximum). */
export interface PcieLinkInfo {
  currentSpeed?: number | null;
  currentWidth?: number | null;
  maxSpeed?: number | null;
  maxWidth?: number | null;
  /** Where the link was observed: 'endpoint' (the GPU itself) or 'parent'. */
  source?: string | null;
  /** True only when the GPU endpoint itself reported the link. */
  endpoint?: boolean | null;
  /** Neutral backend category when the link could not be selected. */
  reason?: string | null;
}

export interface PcieIdentitySource {
  deviceKey?: string | null;
  deviceKeys?: string[] | null;
  pnpDeviceId?: string | null;
  pciVendorId?: unknown;
  pciDeviceId?: unknown;
  bdf?: { bus?: unknown; device?: unknown; function?: unknown } | null;
  osController?: { pnpDeviceId?: string | null } | null;
}

/** Why a lookup produced (or did not produce) a link. */
export type PcieLookupReason =
  | 'matched' | 'no-controller' | 'ambiguous' | 'no-link'
  | 'max-only' | 'unconfirmed-gen1x1' | 'invalid';

export interface PcieLookup {
  link: PcieLinkInfo | null;
  reason: PcieLookupReason;
}

const LINK_WIDTHS = [1, 2, 4, 8, 12, 16, 32];

function validSpeed(speed: number): boolean {
  return Number.isInteger(speed) && speed >= 1 && speed <= 6;
}

function validWidth(width: number): boolean {
  return Number.isInteger(width) && LINK_WIDTHS.includes(width);
}

/**
 * Re-validate the payload (it crosses the bridge, so it is untrusted here).
 * Current speed/width are required; the maximum is kept only when it is
 * valid and not below the current link. The unpopulated 1/1/1/1 block is
 * not a link.
 */
export function validPcieLink(value: PcieLinkInfo | null | undefined): {
  currentSpeed: number; currentWidth: number; maxSpeed: number | null; maxWidth: number | null;
} | null {
  if (!value || typeof value !== 'object') return null;
  const currentSpeed = Number(value.currentSpeed);
  const currentWidth = Number(value.currentWidth);
  if (!validSpeed(currentSpeed) || !validWidth(currentWidth)) return null;
  const maxSpeed = Number(value.maxSpeed);
  const maxWidth = Number(value.maxWidth);
  const maxValid = validSpeed(maxSpeed) && validWidth(maxWidth)
    && (maxSpeed > currentSpeed || (maxSpeed === currentSpeed && maxWidth >= currentWidth));
  // A raw 1.0 x1 link is also the unpopulated default block. Keep it only
  // when a validated higher maximum corroborates that a real link exists.
  if (currentSpeed === 1 && currentWidth === 1 && !(maxValid && (maxSpeed > 1 || maxWidth > 1))) return null;
  return {
    currentSpeed, currentWidth,
    maxSpeed: maxValid ? maxSpeed : null,
    maxWidth: maxValid ? maxWidth : null,
  };
}

/** "PCIe 4.0 x8" (the detected current generation and width), or null. */
export function formatPcieLink(value: PcieLinkInfo | null | undefined): string | null {
  const link = validPcieLink(value);
  if (!link) return null;
  return 'PCIe ' + link.currentSpeed.toFixed(1) + ' x' + link.currentWidth;
}

/**
 * Tooltip: the current snapshot, an explicit source when the link came from
 * an ancestor, and the idle caveat. No live polling is implied.
 */
export function pcieLinkTooltip(value: PcieLinkInfo | null | undefined): string | null {
  const link = validPcieLink(value);
  if (!link) return null;
  const endpoint = value?.endpoint !== false;
  const source = typeof value?.source === 'string' && value.source ? value.source : 'parent';
  const attribution = endpoint ? '' : ' reported by ' + source + ' (ancestor link may differ from the GPU endpoint)';
  const current = 'Current: PCIe ' + link.currentSpeed.toFixed(1) + ' x' + link.currentWidth + attribution;
  return current + '. From the last system-info snapshot. The link may downtrain at idle and is not polled live.';
}

/** Neutral, user-facing explanation for a missing link. It never asserts a cause. */
export function pcieUnknownText(reason: PcieLookupReason): string {
  switch (reason) {
    case 'no-controller':
      return 'PCIe link information is unavailable: no matching display controller was found for this GPU.';
    case 'ambiguous':
      return 'PCIe link information is ambiguous: more than one display controller matches this GPU.';
    case 'max-only':
      return 'The current PCIe link was not reported for this GPU.';
    case 'unconfirmed-gen1x1':
      return 'The reported PCIe link is an unconfirmed Gen1 x1 and was not shown.';
    case 'invalid':
      return 'The reported PCIe link values were invalid and were not shown.';
    default:
      return 'The system did not report a usable PCIe link for this GPU.';
  }
}

function nonEmpty(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

function hex4(value: unknown): string | null {
  if (typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 0xffff) {
    return value.toString(16).padStart(4, '0');
  }
  const text = typeof value === 'string' ? value.trim().replace(/^0x/i, '') : '';
  return /^[0-9a-f]{1,8}$/i.test(text) ? text.slice(-4).padStart(4, '0').toLowerCase() : null;
}

/** PNP identity normalized the same way on both sides (case and pnp: prefix). */
function pnpKey(value: unknown): string | null {
  const text = nonEmpty(value);
  if (!text) return null;
  const stripped = text.replace(/^pnp:/i, '').trim().toUpperCase();
  return stripped || null;
}

function pciPair(value: { pnpDeviceId?: string | null; pciVendorId?: unknown; pciDeviceId?: unknown }): string | null {
  const pnp = nonEmpty(value.pnpDeviceId) ?? '';
  const vendor = pnp.match(/(?:^|[\\|&])VEN_([0-9A-F]{4})/i)?.[1] ?? hex4(value.pciVendorId);
  const device = pnp.match(/(?:^|[\\|&])DEV_([0-9A-F]{4})/i)?.[1] ?? hex4(value.pciDeviceId);
  return vendor && device ? vendor.toLowerCase() + ':' + device.toLowerCase() : null;
}

function bdfIdentity(value: unknown): string | null {
  if (typeof value === 'string') {
    const location = value.trim().match(/\bbus\s*(\d+)\s*,?\s*device\s*(\d+)\s*,?\s*function\s*(\d+)/i);
    if (!location) return null;
    const [bus, device, fn] = [Number(location[1]), Number(location[2]), Number(location[3])];
    return bus === 0 && device === 0 && fn === 0 ? null : bus + ':' + device + '.' + fn;
  }
  if (value && typeof value === 'object') {
    const raw = value as { bus?: unknown; device?: unknown; function?: unknown };
    const [bus, device, fn] = [Number(raw.bus), Number(raw.device), Number(raw.function ?? 0)];
    if (![bus, device, fn].every(Number.isInteger)) return null;
    if (bus < 0 || bus > 0xff || device < 0 || device > 0x1f || fn < 0 || fn > 7) return null;
    return bus === 0 && device === 0 && fn === 0 ? null : bus + ':' + device + '.' + fn;
  }
  return null;
}

/**
 * Resolve the link of the ONE controller that provably belongs to this adapter.
 *
 * Three exact identities are tried in order - all device key aliases
 * (including pnp: forms), PNP id, PCI vendor:device pair plus location - and a
 * strategy only applies when its identity is unique on both sides. A unique
 * match owns the answer even when it has no link; only a strategy with no
 * match may fall through to a weaker one. Array order is never identity.
 */
export function pcieLinkLookupForIdentity(
  device: PcieIdentitySource | null | undefined,
  controllers: VideoControllerInfo[] | null | undefined,
): PcieLookup {
  if (!device || !Array.isArray(controllers) || controllers.length === 0) {
    return { link: null, reason: 'no-controller' };
  }
  const strategies: Array<[string[], (controller: VideoControllerInfo) => string[]]> = [
    [
      [device.deviceKey, ...(device.deviceKeys ?? [])]
        .filter((key): key is string => nonEmpty(key) !== null && !/^pnp:/i.test(key!.trim()))
        .map((key) => key.trim().toLowerCase()),
      (controller) => [controller.deviceKey].filter((key): key is string => nonEmpty(key) !== null)
        .map((key) => key!.trim().toLowerCase()),
    ],
    [
      // pnp: aliases are PNP identities, normalized like the controller's id.
      [pnpKey(device.pnpDeviceId), pnpKey(device.osController?.pnpDeviceId),
        ...(device.deviceKeys ?? []).filter((key) => /^pnp:/i.test(key?.trim() ?? '')).map(pnpKey)]
        .filter((key): key is string => key !== null),
      (controller) => [pnpKey(controller.pnpDeviceId)].filter((key): key is string => key !== null),
    ],
    [
      (() => { const pair = pciPair({ pciVendorId: device.pciVendorId, pciDeviceId: device.pciDeviceId });
        const bdf = bdfIdentity(device.bdf); return pair && bdf ? [pair + '@' + bdf] : []; })(),
      (controller) => { const pair = pciPair(controller);
        const bdf = bdfIdentity(controller.locationInfo); return pair && bdf ? [pair + '@' + bdf] : []; },
    ],
  ];
  for (const [deviceKeys, controllerKeys] of strategies) {
    const wanted = new Set(deviceKeys);
    if (wanted.size === 0) continue;
    const identities = controllers.map((controller) => [...new Set(controllerKeys(controller))]);
    const matches = identities.map((keys, index) => ({ index, keys }))
      .filter((entry) => entry.keys.some((key) => wanted.has(key)));
    if (matches.length === 0) continue;
    // Ambiguous on either side: never fall through to a weaker strategy.
    if (matches.length > 1 || matches[0].keys.length !== 1) return { link: null, reason: 'ambiguous' };
    const controller = controllers[matches[0].index];
    // Canonical nested payload wins. A legacy top-level pcieReason is read-only
    // tolerance for version skew; the backend never emits it.
    const reported = controller.pcie
      ?? (typeof controller.pcieReason === 'string' && controller.pcieReason
        ? { reason: controller.pcieReason } : null);
    if (reported?.reason === 'invalid-type-or-size') return { link: null, reason: 'invalid' };
    if (reported?.reason === 'uncorroborated-gen1x1') return { link: null, reason: 'unconfirmed-gen1x1' };
    if (reported?.reason === 'max-only') return { link: null, reason: 'max-only' };
    if (validPcieLink(reported)) return { link: reported!, reason: 'matched' };
    const maxOnly = Number(reported?.maxSpeed) >= 1 && Number(reported?.maxWidth) >= 1;
    return { link: null, reason: maxOnly ? 'max-only' : 'no-link' };
  }
  return { link: null, reason: 'no-controller' };
}

/** Compatibility wrapper: the matched link, or null. */
export function pcieLinkForIdentity(
  device: PcieIdentitySource | null | undefined,
  controllers: VideoControllerInfo[] | null | undefined,
): PcieLinkInfo | null {
  return pcieLinkLookupForIdentity(device, controllers).link;
}

// ---------------------------------------------------------------------------
// One-shot Intel-driver PCIe fallback (bridge request + untrusted reply).
//
// The Dashboard invokes the existing read-only pcie:check-link channel once
// per app session for the first eligible discrete Intel GPU. The OS snapshot
// keeps priority; this driver reply is only used when the OS snapshot has no
// validated link. The maximum is retained only for validation, never surfaced.
// ---------------------------------------------------------------------------

export interface PcieDriverDeviceSource {
  deviceKey?: string | null;
  deviceKeys?: string[] | null;
  pciVendorId?: unknown;
  pciDeviceId?: unknown;
  pnpDeviceId?: string | null;
  bdf?: { domain?: unknown; bus?: unknown; device?: unknown; function?: unknown } | null;
  driverVersion?: string | null;
  integrated?: boolean | null;
  mobile?: boolean | null;
  osController?: { pnpDeviceId?: string | null; driverVersion?: string | null } | null;
}

const PCIE_CHECK_KINDS: PcieCheckKind[] = ['ok', 'max-only', 'status', 'unknown', 'unsupported', 'error'];
const PCIE_CHECK_STATUSES: PcieCheckStatus[] = ['good', 'unknown', 'quality-issues', 'stability-issues', 'link-error'];
const PCIE_CHECK_CURRENT_STATUSES: PcieCheckStatus[] = ['unknown', 'quality-issues', 'stability-issues'];

function driverStatusAllowsCurrent(kind: 'ok' | 'status', status: PcieCheckStatus): boolean {
  if (kind === 'ok') return status === 'good';
  if (kind === 'status') return PCIE_CHECK_CURRENT_STATUSES.includes(status);
  return false;
}

const PCIE_CHECK_UNKNOWN_REASONS = ['uncorroborated-gen1x1', 'inconsistent-status-flags', 'invalid-current', 'current-unknown', 'invalid-status'];
const PCIE_CHECK_UNSUPPORTED_REASONS = ['not-intel', 'no-bdf', 'no-device', 'ambiguous-device', 'identity-mismatch',
  'integrated', 'mobile', 'device-not-unique', 'missing-symbol', 'driver-unavailable', 'driver-refused'];
const PCIE_CHECK_ERROR_REASONS = ['invalid-request', 'driver-error', 'device-fault', 'invalid-state', 'timeout',
  'busy', 'recovery-busy', 'not-available', 'permission', 'low-power', 'dependency'];

function intRange(value: unknown, min: number, max: number): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= min && value <= max ? value : null;
}

function pciIdNumber(value: unknown): number | null {
  if (typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 0xffff) return value;
  if (typeof value !== 'string') return null;
  const text = value.trim().replace(/^0x/i, '');
  if (!/^[0-9a-f]{1,8}$/i.test(text)) return null;
  const parsed = Number.parseInt(text, 16);
  return Number.isInteger(parsed) && parsed >= 0 && parsed <= 0xffff ? parsed : null;
}

/** Canonical PNP identity: Windows PNP ids are case-insensitive and may
 *  carry incidental whitespace; the native side normalizes identically. */
function normalizePnp(value: string): string {
  return value.replace(/[\s\0]/g, '').toUpperCase();
}

function driverPnpFromDevice(device: PcieDriverDeviceSource): string | null {
  const direct = nonEmpty(device.osController?.pnpDeviceId) ?? nonEmpty(device.pnpDeviceId);
  if (direct) return normalizePnp(direct);
  const aliases = (Array.isArray(device.deviceKeys) ? device.deviceKeys : [])
    .map((key) => nonEmpty(key))
    .filter((key): key is string => key !== null && /^pnp:/i.test(key))
    .map((key) => normalizePnp(key.replace(/^pnp:/i, '')))
    .filter(Boolean);
  const unique = [...new Set(aliases)];
  return unique.length === 1 ? unique[0] : null;
}

function driverBdfFromDevice(device: PcieDriverDeviceSource): PcieCheckBdf | null {
  const raw = device.bdf;
  if (!raw || typeof raw !== 'object') return null;
  const bus = intRange(raw.bus, 0, 0xff);
  const deviceNumber = intRange(raw.device, 0, 0x1f);
  const fn = intRange(raw.function, 0, 7);
  if (bus === null || deviceNumber === null || fn === null) return null;
  if (bus === 0 && deviceNumber === 0 && fn === 0) return null;
  const domain = raw.domain === undefined || raw.domain === null ? null : intRange(raw.domain, 0, 0xffffffff);
  if (raw.domain !== undefined && raw.domain !== null && domain === null) return null;
  return { domain, bus, device: deviceNumber, function: fn };
}

function driverVersionFromDevice(device: PcieDriverDeviceSource): string | null {
  return nonEmpty(device.driverVersion) ?? nonEmpty(device.osController?.driverVersion);
}

/**
 * Build one explicit one-shot request; null when the device is not an
 * eligible discrete Intel GPU (Intel 0x8086, non-integrated/non-mobile,
 * deviceKey, normalized PNP id, nonzero BDF and device id).
 */
export function pcieDriverRequestForDevice(
  device: PcieDriverDeviceSource | null | undefined,
  generation: number,
): PcieCheckRequest | null {
  if (!device || !Number.isSafeInteger(generation) || generation < 1) return null;
  if (device.integrated === true || device.mobile === true) return null;
  const vendorId = pciIdNumber(device.pciVendorId);
  if (vendorId !== 0x8086) return null;
  const deviceId = pciIdNumber(device.pciDeviceId);
  if (deviceId === null) return null;
  const deviceKey = nonEmpty(device.deviceKey);
  if (!deviceKey) return null;
  const pnpDeviceId = driverPnpFromDevice(device);
  if (!pnpDeviceId) return null;
  const bdf = driverBdfFromDevice(device);
  if (!bdf) return null;
  return {
    v: 1, deviceKey, pnpDeviceId, bdf, vendorId, deviceId,
    driverVersion: driverVersionFromDevice(device), generation,
  };
}

export function pcieDriverEligible(device: PcieDriverDeviceSource | null | undefined): boolean {
  return pcieDriverRequestForDevice(device, 1) !== null;
}

function validDriverSpeed(value: unknown): PcieCheckSpeed | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as { gen?: unknown; width?: unknown };
  const gen = intRange(raw.gen, 1, 6);
  const width = Number.isInteger(raw.width) && LINK_WIDTHS.includes(Number(raw.width)) ? Number(raw.width) : null;
  if (gen === null || width === null) return null;
  return { gen, width };
}

function driverSpeedAtLeast(left: PcieCheckSpeed, right: PcieCheckSpeed): boolean {
  return left.gen > right.gen || (left.gen === right.gen && left.width >= right.width);
}

function parseTargetBdf(value: unknown): PcieCheckBdf | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as { domain?: unknown; bus?: unknown; device?: unknown; function?: unknown };
  const bus = intRange(raw.bus, 0, 0xff);
  const device = intRange(raw.device, 0, 0x1f);
  const fn = intRange(raw.function, 0, 7);
  if (bus === null || device === null || fn === null) return null;
  if (bus === 0 && device === 0 && fn === 0) return null;
  const domain = raw.domain === undefined || raw.domain === null ? null : intRange(raw.domain, 0, 0xffffffff);
  if (raw.domain !== undefined && raw.domain !== null && domain === null) return null;
  return { domain, bus, device, function: fn };
}

function parseTarget(value: unknown): PcieCheckTarget | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  const deviceKey = nonEmpty(raw.deviceKey);
  if (!deviceKey) return null;
  const generation = Number.isSafeInteger(raw.generation) && Number(raw.generation) >= 0
    ? Number(raw.generation) : null;
  if (generation === null) return null;
  if (raw.driverVersion !== null && raw.driverVersion !== undefined && typeof raw.driverVersion !== 'string') return null;
  const driverVersion = typeof raw.driverVersion === 'string' && raw.driverVersion.length > 0
    ? raw.driverVersion : null;
  let bdf: PcieCheckBdf | null = null;
  if (raw.bdf !== null && raw.bdf !== undefined) {
    bdf = parseTargetBdf(raw.bdf);
    if (!bdf) return null;
  }
  return { deviceKey, bdf, driverVersion, generation };
}

function targetMatches(target: PcieCheckTarget, request: PcieCheckRequest, kind: PcieCheckKind): boolean {
  if (target.deviceKey !== request.deviceKey) return false;
  if (target.generation !== request.generation) return false;
  if (target.driverVersion !== request.driverVersion) return false;
  if (target.bdf === null) return kind === 'unsupported' || kind === 'error';
  if (target.bdf.bus !== request.bdf.bus || target.bdf.device !== request.bdf.device
    || target.bdf.function !== request.bdf.function) return false;
  if (request.bdf.domain !== null && target.bdf.domain !== request.bdf.domain) return false;
  return true;
}

/**
 * Treat the bridge reply as untrusted. A current link is accepted only for
 * GOOD `ok` replies and `unknown`, `quality-issues` or `stability-issues`
 * status replies. `link-error` never carries current or maximum values. A
 * target mismatch, malformed field or impossible kind returns null (discard);
 * an inconsistent maximum is dropped instead.
 */
export function normalizePcieDriverReply(
  value: unknown,
  request: PcieCheckRequest | null | undefined,
): PcieCheckReply | null {
  if (!request || !value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  if (raw.v !== 1) return null;
  const kind = typeof raw.kind === 'string' && PCIE_CHECK_KINDS.includes(raw.kind as PcieCheckKind)
    ? raw.kind as PcieCheckKind : null;
  if (!kind) return null;
  const target = parseTarget(raw.target);
  if (!target || !targetMatches(target, request, kind)) return null;
  if (raw.source !== 'sysman' && raw.source !== 'mock') return null;
  if (raw.snapshot !== true) return null;
  const capturedAt = Number(raw.capturedAt);
  if (!Number.isFinite(capturedAt) || capturedAt <= 0 || !Number.isSafeInteger(capturedAt)) return null;
  const stillRunning = raw.stillRunning === true;
  if (raw.stillRunning !== undefined && typeof raw.stillRunning !== 'boolean') return null;
  let status: PcieCheckStatus | null = null;
  if (raw.status !== null && raw.status !== undefined) {
    if (typeof raw.status !== 'string' || !PCIE_CHECK_STATUSES.includes(raw.status as PcieCheckStatus)) return null;
    status = raw.status as PcieCheckStatus;
  }
  let current: PcieCheckSpeed | null = null;
  if (raw.current !== null && raw.current !== undefined) {
    current = validDriverSpeed(raw.current);
    if (!current) return null;
  }
  let max: PcieCheckSpeed | null = null;
  if (raw.max !== null && raw.max !== undefined) {
    // A malformed maximum is dropped, never substituted for current.
    max = validDriverSpeed(raw.max);
  }
  const reason = raw.reason === null || raw.reason === undefined ? null
    : (typeof raw.reason === 'string' ? raw.reason : null);
  const source = raw.source as 'sysman' | 'mock';
  const base: PcieCheckReply = {
    v: 1, kind, target, current: null, max: null, status: null, reason: null,
    source, snapshot: true, capturedAt, stillRunning: false,
  };
  if (kind === 'ok') {
    if (status !== 'good' || !current || stillRunning) return null;
    if (current.gen === 1 && current.width === 1
      && !(max && (max.gen > 1 || max.width > 1))) {
      return { ...base, kind: 'unknown', status: 'good', reason: 'uncorroborated-gen1x1', current: null, max: null };
    }
    if (max && !driverSpeedAtLeast(max, current)) max = null;
    return { ...base, current, max, status: 'good' };
  }
  if (kind === 'status') {
    if (!status || status === 'good' || stillRunning) return null;
    if (status === 'link-error' && (current || max)) return null;
    if (current && !driverStatusAllowsCurrent(kind, status)) return null;
    if (current) {
      if (current.gen === 1 && current.width === 1 && !(max && (max.gen > 1 || max.width > 1))) {
        current = null;
        max = null;
      } else if (max && !driverSpeedAtLeast(max, current)) {
        max = null;
      }
    }
    return { ...base, current, max, status };
  }
  if (kind === 'max-only') {
    if (!max || current || stillRunning || reason !== 'current-unknown') return null;
    return { ...base, max, reason };
  }
  if (kind === 'unknown') {
    if (current || stillRunning || !reason || !PCIE_CHECK_UNKNOWN_REASONS.includes(reason)) return null;
    return { ...base, status, reason, max };
  }
  if (kind === 'unsupported') {
    if (current || max || status || stillRunning || !reason || !PCIE_CHECK_UNSUPPORTED_REASONS.includes(reason)) return null;
    return { ...base, reason };
  }
  // error
  if (current || max || status || !reason || !PCIE_CHECK_ERROR_REASONS.includes(reason)) return null;
  if (stillRunning && reason !== 'timeout' && reason !== 'busy') return null;
  if (reason === 'timeout' && !stillRunning) return null;
  const code = typeof raw.code === 'number' && Number.isInteger(raw.code) && raw.code >= 0
    ? raw.code : null;
  return { ...base, reason, stillRunning, code };
}

/** Validated current link carried by an Intel-driver reply. */
export interface PcieDriverLink {
  kind: 'ok' | 'status';
  status: PcieCheckStatus;
  current: PcieCheckSpeed;
  max: PcieCheckSpeed | null;
  source: 'sysman' | 'mock';
}

/** Extract the driver-reported current link from a normalized reply; null when
 *  the reply carries no usable current link (honest unknown display). */
export function pcieDriverLinkFromReply(reply: PcieCheckReply | null | undefined): PcieDriverLink | null {
  if (!reply || typeof reply !== 'object') return null;
  if (reply.kind !== 'ok' && reply.kind !== 'status') return null;
  const current = validDriverSpeed(reply.current);
  if (!current) return null;
  const status = typeof reply.status === 'string' && PCIE_CHECK_STATUSES.includes(reply.status)
    ? reply.status : null;
  if (!status) return null;
  if (!driverStatusAllowsCurrent(reply.kind, status)) return null;
  let max = validDriverSpeed(reply.max);
  if (max && !driverSpeedAtLeast(max, current)) max = null;
  if (current.gen === 1 && current.width === 1 && !(max && (max.gen > 1 || max.width > 1))) return null;
  if (reply.source !== 'sysman' && reply.source !== 'mock') return null;
  return { kind: reply.kind, status, current, max, source: reply.source };
}

/** "PCIe 3.0 x8" (the detected current generation and width), or null. */
export function formatPcieDriverLink(link: PcieDriverLink | null | undefined): string | null {
  if (!link || !link.current || !driverStatusAllowsCurrent(link.kind, link.status)) return null;
  const gen = link.current.gen;
  const width = link.current.width;
  if (!Number.isInteger(gen) || gen < 1 || gen > 6 || !validWidth(width)) return null;
  return 'PCIe ' + gen.toFixed(1) + ' x' + width;
}

const PCIE_DRIVER_STATUS_LABELS: Record<PcieCheckStatus, string> = {
  good: 'good',
  unknown: 'unknown',
  'quality-issues': 'quality issues',
  'stability-issues': 'stability issues',
  'link-error': 'link error',
};

/** Tooltip for a driver-sourced link: states source and status honestly;
 *  one-shot, never polled live. */
export function pcieDriverLinkTooltip(link: PcieDriverLink | null | undefined): string | null {
  if (!link || !link.current || !driverStatusAllowsCurrent(link.kind, link.status)) return null;
  const status = PCIE_DRIVER_STATUS_LABELS[link.status];
  if (!status) return null;
  const reporter = link.source === 'mock' ? 'Mock Intel driver' : 'Intel driver';
  const current = reporter + ' reports PCIe ' + link.current.gen.toFixed(1) + ' x' + link.current.width
    + ' (link status: ' + status + ')';
  return current + '. One-shot snapshot. It is not polled live.';
}
