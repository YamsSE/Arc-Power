// One-shot Intel-driver PCIe link check (pure, DOM-free).
import type {
  PcieCheckBdf, PcieCheckKind, PcieCheckReply, PcieCheckRequest, PcieCheckSpeed,
  PcieCheckStatus, PcieCheckTarget,
} from '../types.ts';

export interface PcieCheckDeviceSource {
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

const LINK_WIDTHS = [1, 2, 4, 8, 12, 16, 32];
const KINDS: PcieCheckKind[] = ['ok', 'max-only', 'status', 'unknown', 'unsupported', 'error'];
const STATUSES: PcieCheckStatus[] = ['good', 'unknown', 'quality-issues', 'stability-issues', 'link-error'];
const UNKNOWN_REASONS = ['uncorroborated-gen1x1', 'inconsistent-status-flags', 'invalid-current', 'current-unknown', 'invalid-status'];
const UNSUPPORTED_REASONS = ['not-intel', 'no-bdf', 'no-device', 'ambiguous-device', 'identity-mismatch',
  'integrated', 'mobile', 'device-not-unique', 'missing-symbol', 'driver-unavailable', 'driver-refused'];
const ERROR_REASONS = ['invalid-request', 'driver-error', 'device-fault', 'invalid-state', 'timeout',
  'busy', 'recovery-busy', 'not-available', 'permission', 'low-power', 'dependency'];

function nonEmpty(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value : null;
}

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

function pnpFromDevice(device: PcieCheckDeviceSource): string | null {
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

function bdfFromDevice(device: PcieCheckDeviceSource): PcieCheckBdf | null {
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

function driverVersionFromDevice(device: PcieCheckDeviceSource): string | null {
  return nonEmpty(device.driverVersion) ?? nonEmpty(device.osController?.driverVersion);
}

/** Build one explicit request; null when the device is not an eligible Intel discrete GPU. */
export function pcieCheckRequestForDevice(
  device: PcieCheckDeviceSource | null | undefined,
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
  const pnpDeviceId = pnpFromDevice(device);
  if (!pnpDeviceId) return null;
  const bdf = bdfFromDevice(device);
  if (!bdf) return null;
  return {
    v: 1, deviceKey, pnpDeviceId, bdf, vendorId, deviceId,
    driverVersion: driverVersionFromDevice(device), generation,
  };
}

export function pcieCheckEligible(device: PcieCheckDeviceSource | null | undefined): boolean {
  return pcieCheckRequestForDevice(device, 1) !== null;
}

function validSpeed(value: unknown): PcieCheckSpeed | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as { gen?: unknown; width?: unknown };
  const gen = intRange(raw.gen, 1, 6);
  const width = Number.isInteger(raw.width) && LINK_WIDTHS.includes(Number(raw.width)) ? Number(raw.width) : null;
  if (gen === null || width === null) return null;
  return { gen, width };
}

function speedAtLeast(left: PcieCheckSpeed, right: PcieCheckSpeed): boolean {
  return left.gen > right.gen || (left.gen === right.gen && left.width >= right.width);
}

function sameSpeed(left: PcieCheckSpeed, right: PcieCheckSpeed): boolean {
  return left.gen === right.gen && left.width === right.width;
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
 * Treat the backend reply as untrusted. Target mismatches, an invalid current
 * value, malformed fields or an impossible kind return null (discard); an
 * inconsistent maximum is dropped instead. Unknown extra fields are ignored.
 */
export function normalizePcieCheckReply(
  value: unknown,
  request: PcieCheckRequest | null | undefined,
): PcieCheckReply | null {
  if (!request || !value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  if (raw.v !== 1) return null;
  const kind = typeof raw.kind === 'string' && KINDS.includes(raw.kind as PcieCheckKind)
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
  const status = raw.status === null || raw.status === undefined ? null
    : (typeof raw.status === 'string' && STATUSES.includes(raw.status as PcieCheckStatus)
      ? raw.status as PcieCheckStatus : null);
  if (raw.status !== null && raw.status !== undefined && status === null) return null;
  let current: PcieCheckSpeed | null = null;
  if (raw.current !== null && raw.current !== undefined) {
    current = validSpeed(raw.current);
    if (!current) return null;
  }
  let max: PcieCheckSpeed | null = null;
  if (raw.max !== null && raw.max !== undefined) {
    // A malformed maximum is dropped, never substituted for current.
    max = validSpeed(raw.max);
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
      return { ...base, kind: 'unknown', status: 'good', reason: 'uncorroborated-gen1x1',
        current: null, max: null };
    }
    if (max && !speedAtLeast(max, current)) max = null;
    return { ...base, current, max, status: 'good' };
  }
  if (kind === 'max-only') {
    if (!max || current || stillRunning || reason !== 'current-unknown') return null;
    return { ...base, max, reason };
  }
  if (kind === 'status') {
    if (!status || status === 'good' || current || stillRunning) return null;
    return { ...base, status, max };
  }
  if (kind === 'unknown') {
    if (current || stillRunning || !reason || !UNKNOWN_REASONS.includes(reason)) return null;
    return { ...base, status, reason, max };
  }
  if (kind === 'unsupported') {
    if (current || max || status || stillRunning || !reason || !UNSUPPORTED_REASONS.includes(reason)) return null;
    return { ...base, reason };
  }
  // error
  if (current || max || status || !reason || !ERROR_REASONS.includes(reason)) return null;
  if (stillRunning && reason !== 'timeout' && reason !== 'busy') return null;
  if (reason === 'timeout' && !stillRunning) return null;
  const code = typeof raw.code === 'number' && Number.isInteger(raw.code) && raw.code >= 0
    ? raw.code : null;
  return { ...base, reason, stillRunning, code };
}

function captureTimeText(capturedAt: number): string {
  if (!Number.isFinite(capturedAt) || capturedAt <= 0) return 'unknown time';
  return new Date(capturedAt).toISOString();
}

function speedText(speed: PcieCheckSpeed): string {
  return 'PCIe ' + speed.gen.toFixed(1) + ' x' + speed.width;
}

export interface PcieCheckView {
  kind: PcieCheckKind;
  primaryBefore: string;
  linkText: string | null;
  primaryAfter: string;
  detail: string;
  announcement: string;
  mock: boolean;
  stillRunning: boolean;
}

function maxDetail(max: PcieCheckSpeed | null, current: PcieCheckSpeed | null): string {
  if (!max) return 'Maximum not reported. ';
  const same = current ? sameSpeed(max, current) : false;
  return 'Maximum ' + speedText(max) + (same
    ? ' (same as current; capability, not the current link). '
    : ' (capability, not the current link). ');
}

export function formatPcieCheckReply(reply: PcieCheckReply): PcieCheckView {
  const mock = reply.source === 'mock';
  const prefix = mock ? 'Mock Intel driver' : 'Intel driver';
  const captured = captureTimeText(reply.capturedAt);
  const mockNote = mock ? ' Mock fixture; not a real driver read.' : '';
  const snapshotDetail = 'One-shot snapshot captured ' + captured + '; not monitored.';
  const make = (primaryBefore: string, linkText: string | null, primaryAfter: string,
    detail: string, stillRunning = false): PcieCheckView => ({
    kind: reply.kind, primaryBefore, linkText, primaryAfter, detail,
    announcement: (primaryBefore + (linkText ?? '') + primaryAfter + ' ' + detail).trim(),
    mock, stillRunning,
  });
  if (reply.kind === 'ok' && reply.current) {
    const current = reply.current;
    const currentLink = speedText(current);
    const suffix = current.gen === 1 && current.width === 1
      ? ' current (snapshot; may be idle or downtrained).'
      : ' current.';
    const detail = maxDetail(reply.max ?? null, current)
      + 'One-shot snapshot captured ' + captured
      + '; the link can downtrain at idle and is not monitored.' + mockNote;
    return make(prefix + ': ', currentLink, suffix, detail);
  }
  if (reply.kind === 'max-only' && reply.max) {
    return make(prefix + ': current link not reported - maximum ' + speedText(reply.max) + '.',
      null, '',
      'The maximum is a capability, not the current link. ' + snapshotDetail + mockNote);
  }
  if (reply.kind === 'status' && reply.status) {
    const labels: Record<PcieCheckStatus, string> = {
      good: 'good', unknown: 'unknown', 'quality-issues': 'quality issues',
      'stability-issues': 'stability issues', 'link-error': 'link error',
    };
    return make(prefix + ': PCIe link status: ' + labels[reply.status]
      + ' - current link not reported.', null, '',
      maxDetail(reply.max ?? null, null) + snapshotDetail + mockNote);
  }
  if (reply.kind === 'unknown') {
    const reasons: Record<string, string> = {
      'uncorroborated-gen1x1': 'the reported PCIe Gen1 x1 link was not corroborated and was not shown.',
      'inconsistent-status-flags': 'the reported PCIe link status flags were inconsistent; no current link was shown.',
      'invalid-current': 'the reported PCIe link values were not usable; no current link was shown.',
      'current-unknown': 'the current PCIe link was not reported; no current link was shown.',
      'invalid-status': 'the reported PCIe link status was not valid; no current link was shown.',
    };
    const sentence = reasons[reply.reason ?? ''] ?? 'the reported PCIe link was not usable; it was not shown.';
    return make(prefix + ': ' + sentence, null, '',
      maxDetail(reply.max ?? null, null) + snapshotDetail + mockNote);
  }
  if (reply.kind === 'unsupported') {
    const reason = reply.reason ?? '';
    let sentence: string;
    if (reason === 'not-intel') {
      sentence = 'This GPU is not an Intel adapter; the OS snapshot beside the GPU name is unchanged.';
    } else if (reason === 'integrated' || reason === 'mobile') {
      sentence = 'The Intel driver PCIe check is not available for integrated or mobile GPUs; the OS snapshot beside the GPU name is unchanged.';
    } else if (reason === 'no-bdf' || reason === 'no-device' || reason === 'ambiguous-device' || reason === 'identity-mismatch') {
      sentence = "The selected GPU's PCIe location could not be proven; no driver read was made.";
    } else if (reason === 'device-not-unique') {
      sentence = "The Intel driver's PCIe device could not be matched uniquely; no link state was read.";
    } else {
      sentence = 'The Intel driver did not report PCIe link state for this GPU. The OS snapshot beside the GPU name is unchanged.';
    }
    const primary = mock ? 'Mock Intel driver: ' + sentence : sentence;
    return make(primary, null, '', snapshotDetail + ' No current link was shown.' + mockNote);
  }
  const reason = reply.reason ?? '';
  const errors: Record<string, string> = {
    timeout: 'The Intel driver did not answer in time. The one-time read may still be running; it was not cancelled, and no second read was started by this check.',
    busy: 'Another PCIe link check is still running; no second driver read was started.',
    'driver-error': 'PCIe link check failed - the Intel driver returned an error. A later one-shot check may be selected explicitly.',
    'device-fault': 'The Intel driver reported a device fault; the PCIe link was not read.',
    'invalid-state': 'The Intel driver returned an invalid PCIe state; it was not shown.',
    'invalid-request': 'The PCIe link check request was invalid; no driver read was made.',
    'not-available': 'The Intel PCIe state is not available right now; no current link was shown.',
    permission: 'The Intel driver refused the PCIe read because permission is insufficient; no current link was shown.',
    'low-power': 'The GPU is in a low-power state, so the Intel driver did not report its PCIe link.',
    dependency: 'A required driver dependency is unavailable, so the Intel PCIe link was not read.',
    'recovery-busy': 'The PCIe check was not started because another operation is busy.',
  };
  const sentence = errors[reason] ?? 'PCIe link check failed; no current link was shown.';
  const detail = reply.stillRunning
    ? 'Still running; not cancelled. One-shot request recorded ' + captured
      + '; no current link was shown.' + mockNote
    : snapshotDetail + ' No current link was shown.' + mockNote;
  return make((mock ? 'Mock Intel driver: ' : '') + sentence, null, '', detail,
    reply.stillRunning === true);
}

export function invalidPcieCheckView(source: 'sysman' | 'mock' = 'sysman'): PcieCheckView {
  const mock = source === 'mock';
  const primary = 'The Intel driver\'s PCIe link reply could not be used; no current link was shown.';
  const detail = 'One-shot snapshot; prior values were cleared and no link was shown.'
    + (mock ? ' Mock fixture; not a real driver read.' : '');
  return {
    kind: 'error', primaryBefore: primary, linkText: null, primaryAfter: '',
    detail, announcement: primary + ' ' + detail, mock, stillRunning: false,
  };
}

export interface PcieCheckEntry {
  phase: 'loading' | 'result';
  generation: number;
  request: PcieCheckRequest;
  reply: PcieCheckReply | null;
  invalid: boolean;
}

export type PcieCheckApplyOutcome =
  | { outcome: 'applied'; key: string; entry: PcieCheckEntry }
  | { outcome: 'invalid'; key: string; entry: PcieCheckEntry }
  | { outcome: 'stale'; key: string; cleared: true }
  | { outcome: 'ignored' };

function sameRequestIdentity(request: PcieCheckRequest, other: PcieCheckRequest): boolean {
  return request.deviceKey === other.deviceKey
    && request.pnpDeviceId === other.pnpDeviceId
    && request.bdf.domain === other.bdf.domain
    && request.bdf.bus === other.bdf.bus
    && request.bdf.device === other.bdf.device
    && request.bdf.function === other.bdf.function
    && request.vendorId === other.vendorId
    && request.deviceId === other.deviceId
    && request.driverVersion === other.driverVersion;
}

/** Per-device one-shot lifecycle: one in-flight request, stale replies ignored. */
export class PcieCheckState {
  private entries = new Map<string, PcieCheckEntry>();
  private generations = new Map<string, number>();

  begin(device: PcieCheckDeviceSource | null | undefined): PcieCheckRequest | null {
    const key = nonEmpty(device?.deviceKey);
    if (!key) return null;
    const existing = this.entries.get(key);
    if (existing?.phase === 'loading') return null;
    const generation = (this.generations.get(key) ?? 0) + 1;
    if (!Number.isSafeInteger(generation)) return null;
    const request = pcieCheckRequestForDevice(device, generation);
    if (!request) return null;
    this.generations.set(key, generation);
    this.entries.set(key, { phase: 'loading', generation, request, reply: null, invalid: false });
    return request;
  }

  get(key: string): PcieCheckEntry | null {
    return this.entries.get(key) ?? null;
  }

  apply(value: unknown, currentDevice: PcieCheckDeviceSource | null | undefined): PcieCheckApplyOutcome {
    const pendingKey = nonEmpty(currentDevice?.deviceKey);
    const pending = pendingKey ? this.entries.get(pendingKey) : undefined;
    // A reply that names no target cannot be attributed to any card. The card
    // that was waiting must not stay in the loading phase forever: end it with
    // an honest invalid result (never a link value).
    const failPending = (): PcieCheckApplyOutcome => {
      if (!pendingKey || !pending || pending.phase !== 'loading') return { outcome: 'ignored' };
      const invalid: PcieCheckEntry = {
        phase: 'result', generation: pending.generation, request: pending.request,
        reply: null, invalid: true,
      };
      this.entries.set(pendingKey, invalid);
      return { outcome: 'invalid', key: pendingKey, entry: invalid };
    };
    if (!value || typeof value !== 'object') return failPending();
    const raw = value as { target?: unknown };
    const target = raw.target && typeof raw.target === 'object'
      ? raw.target as { deviceKey?: unknown; generation?: unknown } : null;
    const key = target && typeof target.deviceKey === 'string' ? target.deviceKey : null;
    if (!key) return failPending();
    const entry = this.entries.get(key);
    if (!entry || entry.phase !== 'loading') return { outcome: 'ignored' };
    if (target && (target.deviceKey !== entry.request.deviceKey
      || target.generation !== entry.request.generation)) {
      // A stale reply for an older generation never touches the newer request.
      return { outcome: 'ignored' };
    }
    if (!currentDevice || currentDevice.deviceKey !== entry.request.deviceKey) {
      this.entries.delete(key);
      return { outcome: 'stale', key, cleared: true };
    }
    const currentRequest = pcieCheckRequestForDevice(currentDevice, entry.generation);
    if (!currentRequest || !sameRequestIdentity(currentRequest, entry.request)) {
      this.entries.delete(key);
      return { outcome: 'stale', key, cleared: true };
    }
    const reply = normalizePcieCheckReply(value, entry.request);
    if (!reply) {
      const invalid: PcieCheckEntry = {
        phase: 'result', generation: entry.generation, request: entry.request,
        reply: null, invalid: true,
      };
      this.entries.set(key, invalid);
      return { outcome: 'invalid', key, entry: invalid };
    }
    const result: PcieCheckEntry = {
      phase: 'result', generation: entry.generation, request: entry.request,
      reply, invalid: false,
    };
    this.entries.set(key, result);
    return { outcome: 'applied', key, entry: result };
  }

  fail(key: string, generation: number): boolean {
    const entry = this.entries.get(key);
    if (!entry || entry.phase !== 'loading' || entry.generation !== generation) return false;
    this.entries.set(key, {
      phase: 'result', generation, request: entry.request, reply: null, invalid: true,
    });
    return true;
  }

  dismiss(key: string): void {
    this.entries.delete(key);
  }

  clear(): void {
    this.entries.clear();
  }

  prune(devices: Array<PcieCheckDeviceSource | null | undefined>): string[] {
    const active = new Map<string, PcieCheckDeviceSource>();
    for (const device of devices) {
      const key = nonEmpty(device?.deviceKey);
      if (device && key) active.set(key, device);
    }
    const removed: string[] = [];
    for (const [key, entry] of [...this.entries]) {
      const device = active.get(key);
      const current = device ? pcieCheckRequestForDevice(device, entry.generation) : null;
      if (!current || !sameRequestIdentity(current, entry.request)) {
        this.entries.delete(key);
        removed.push(key);
      }
    }
    return removed;
  }
}
