import type { VfCurvePoint } from './vf-curve.ts';

export interface VfDiagnosticPoint {
  idx: number;
  reqNormFMhz: number;
  reqNormVMv: number;
  effNormFMhz: number;
  effNormVMv: number;
  deltaFMhz: number;
  deltaVMv: number;
  toleranceFMhz: number;
  toleranceVMv: number;
}

export interface VfRollbackDiagnostic {
  attempted: boolean;
  setterCount: number;
  reason: string;
  setResult?: string | number | null;
}

export interface VfDiagnostic {
  code: string;
  phase: string;
  points: VfDiagnosticPoint[];
  flags: string[];
  setterCount: number;
  rollback: VfRollbackDiagnostic;
  verifyReason: string;
  proofSource: string;
  deviceKey?: string | null;
}

export interface VfApplyOutcome {
  adopt: boolean;
  notice?: string;
  rejectText?: string;
  latched: boolean;
  diagnostic: VfDiagnostic | null;
}

interface VfPerControlLike {
  ok?: boolean;
  errorCode?: string;
  vfDiagnostic?: VfDiagnostic | null;
  deviceKey?: string | null;
  cleanupPending?: boolean;
}

let lastDiagnostic: VfDiagnostic | null = null;

export function recordVfDiagnostic(diagnostic: VfDiagnostic | null): void {
  if (diagnostic) lastDiagnostic = diagnostic;
}

export function lastVfDiagnostic(): VfDiagnostic | null {
  return lastDiagnostic;
}

/**
 * The ONE shared per-device VF cleanup-latch store (spec R1-R4/AC5).
 *
 * Authority is the native envelope only: an explicit cleanupPending
 * boolean is the post-op state, otherwise a VF_CLEANUP_PENDING /
 * cleanup-pending diagnostic is. An ABSENT boolean never clears a latch
 * (an ordinary successful outcome is not a verified stock recovery), and
 * nothing here is cleared by a read, refresh, render, mode switch or
 * toast. The only clearances are an authoritative cleanupPending:false
 * envelope and recordVfVerifiedStockRecovery, which callers may invoke
 * solely after a proven-stock success. The first latch-setting diagnostic
 * for a device is retained verbatim while latched; later blocked attempts
 * never overwrite it. An unknown device key is not latched. The empty key
 * is the legacy unknown-device bucket (envelopes predating deviceKey),
 * so a latch reported without a key still blocks this renderer's device
 * instead of vanishing.
 */
export interface VfCleanupDeviceState {
  deviceKey: string;
  latched: boolean;
  firstDiagnostic: VfDiagnostic | null;
}

const cleanupByDevice = new Map<string, VfCleanupDeviceState>();

function vfCleanupKey(deviceKey?: string | null): string {
  return typeof deviceKey === 'string' ? deviceKey : '';
}

export function vfCleanupStateForDevice(deviceKey?: string | null): VfCleanupDeviceState {
  const key = vfCleanupKey(deviceKey);
  const state = cleanupByDevice.get(key);
  return state ? { ...state } : { deviceKey: key, latched: false, firstDiagnostic: null };
}

export function isVfCleanupLatched(deviceKey?: string | null): boolean {
  return cleanupByDevice.get(vfCleanupKey(deviceKey))?.latched === true;
}

export function recordVfCleanupFromEnvelope(
  per: VfPerControlLike | null | undefined,
  deviceKey?: string | null,
): VfCleanupDeviceState {
  const diagnostic = per?.vfDiagnostic ?? null;
  const resolvedKey = typeof deviceKey === 'string' && deviceKey.length > 0
    ? deviceKey
    : (per?.deviceKey ?? diagnostic?.deviceKey ?? null);
  const key = vfCleanupKey(resolvedKey);
  const previous = cleanupByDevice.get(key)
    ?? { deviceKey: key, latched: false, firstDiagnostic: null };
  let latched = previous.latched;
  if (typeof per?.cleanupPending === 'boolean') {
    latched = per.cleanupPending;
  } else if (diagnostic?.code === 'VF_CLEANUP_PENDING' || per?.errorCode === 'cleanup-pending') {
    latched = true;
  }
  const next: VfCleanupDeviceState = {
    deviceKey: key,
    latched,
    firstDiagnostic: latched
      ? (previous.latched && previous.firstDiagnostic ? previous.firstDiagnostic : diagnostic ?? previous.firstDiagnostic)
      : null,
  };
  cleanupByDevice.set(key, next);
  // Copy-diagnostics surface: while latched, the FIRST failure diagnostic
  // is the one retained for copying — later blocked attempts (fresh
  // VF_CLEANUP_PENDING envelopes) must never overwrite it. Once cleared,
  // the latest diagnostic resumes as the copy source.
  if (diagnostic) {
    lastDiagnostic = next.latched && next.firstDiagnostic ? next.firstDiagnostic : diagnostic;
  }
  return { ...next };
}

export function recordVfVerifiedStockRecovery(deviceKey?: string | null): VfCleanupDeviceState {
  const key = vfCleanupKey(deviceKey);
  const next: VfCleanupDeviceState = { deviceKey: key, latched: false, firstDiagnostic: null };
  cleanupByDevice.set(key, next);
  return { ...next };
}

/**
 * Apply a recovery-transaction reply to the shared latch store. Only a proven
 * success (the host's readBackProven + settled journal verdict) clears; a
 * refusal, timeout or unproven read keeps the latch exactly as it was.
 */
export function recordVfRecoveryReply(
  outcome: { success: boolean } | null | undefined,
  deviceKey?: string | null,
): VfCleanupDeviceState {
  return outcome?.success === true
    ? recordVfVerifiedStockRecovery(deviceKey)
    : vfCleanupStateForDevice(deviceKey);
}

const signed = (value: number): string => (value >= 0 ? '+' : '') + value;

function largestResidual(points: VfDiagnosticPoint[]): VfDiagnosticPoint | null {
  let best: VfDiagnosticPoint | null = null;
  for (const point of points) {
    if (!best
      || Math.abs(point.deltaFMhz) > Math.abs(best.deltaFMhz)
      || (Math.abs(point.deltaFMhz) === Math.abs(best.deltaFMhz)
        && Math.abs(point.deltaVMv) > Math.abs(best.deltaVMv))) {
      best = point;
    }
  }
  return best;
}

function pointNotice(code: string, point: VfDiagnosticPoint): string {
  return point.deltaFMhz !== 0
    ? code + ': Point ' + (point.idx + 1) + ' ' + signed(point.deltaFMhz) + ' MHz'
    : code + ': Point ' + (point.idx + 1) + ' ' + signed(point.deltaVMv) + ' mV';
}

export function classifyVfApplyOutcome(
  per: VfPerControlLike | null | undefined,
  requested?: VfCurvePoint[] | null,
  effective?: VfCurvePoint[] | null,
  deviceKey?: string | null,
): VfApplyOutcome {
  const diagnostic = per?.vfDiagnostic ?? null;
  // Record into the shared per-device store first (also refreshes the
  // last-diagnostic slot). The outcome's latched flag describes THIS
  // envelope; the store separately retains a prior latch until an
  // authoritative cleanupPending:false or a verified-stock recording.
  recordVfCleanupFromEnvelope(per, deviceKey);
  const latched = typeof per?.cleanupPending === 'boolean'
    ? per.cleanupPending
    : diagnostic?.code === 'VF_CLEANUP_PENDING' || per?.errorCode === 'cleanup-pending';
  if (latched) {
    return {
      adopt: false,
      rejectText: 'VF cleanup pending — verified stock recovery required before applying VF changes.',
      latched: true,
      diagnostic,
    };
  }
  if (!diagnostic) {
    // Never adopt on per.ok alone: without a native diagnostic proof, a
    // verified effective read-back must actually be present.
    return {
      adopt: per?.ok === true && Array.isArray(effective) && effective.length > 0,
      latched: false,
      diagnostic: null,
    };
  }
  if (per?.ok) {
    let notice: string | undefined;
    if (diagnostic.proofSource === 'session_replay') {
      notice = 'Session replay: verified curve already live (' + diagnostic.code + ').';
    } else {
      const spillFlag = diagnostic.flags?.find((flag) => flag.startsWith('VF_NEIGHBOR_SPILL'));
      const spillPoint = diagnostic.points?.find(
        (p) => p.reqNormFMhz === 0 && p.reqNormVMv === 0 && (p.deltaFMhz !== 0 || p.deltaVMv !== 0),
      );
      if (spillFlag && spillPoint) {
        notice = pointNotice(spillFlag.split(' ')[0], spillPoint);
      } else if (diagnostic.code === 'VF_ACCEPTED_NORMALIZED') {
        const largest = largestResidual(diagnostic.points ?? []);
        notice = largest && largest.deltaFMhz !== 0
          ? pointNotice(diagnostic.code, largest)
          : largest && largest.deltaVMv !== 0
            ? diagnostic.code + ': Point ' + (largest.idx + 1) + ' ' + signed(largest.deltaVMv) + ' mV'
            : diagnostic.code + ': adopted at a shifted voltage origin.';
      }
    }
    return { adopt: true, notice, latched: false, diagnostic };
  }
  let rejectText: string;
  if (diagnostic.code === 'VF_PLATEAU_CLAMPED') {
    const point = (diagnostic.points ?? []).find(
      (p) => [0, 8, 9].includes(p.idx)
        && (p.reqNormFMhz !== 0 || p.reqNormVMv !== 0)
        && p.effNormFMhz === 0 && p.effNormVMv === 0,
    ) ?? diagnostic.points?.[0];
    if (point) {
      const stockFreq = effective?.[point.idx]?.freqMhz
        ?? (requested?.[point.idx] ? requested[point.idx].freqMhz - point.reqNormFMhz : 0);
      rejectText = point.idx === 0
        ? 'Point 1 is at the ' + stockFreq + ' MHz stock frequency — Intel kept stock frequency; your edit was not applied.'
        : 'Point ' + (point.idx + 1) + ' is at the ' + stockFreq + ' MHz maximum — Intel kept stock frequency; your edit was not applied.';
    } else {
      rejectText = 'Intel kept stock frequency; your edit was not applied.';
    }
  } else {
    const largest = largestResidual(diagnostic.points ?? []);
    if (largest && requested?.[largest.idx] && effective?.[largest.idx]) {
      rejectText = 'Point ' + (largest.idx + 1) + ': requested ' + requested[largest.idx].freqMhz
        + ' MHz, effective ' + effective[largest.idx].freqMhz
        + ' MHz (Δ' + signed(largest.deltaFMhz) + ' MHz). Your edit was not applied.';
    } else if (largest) {
      rejectText = 'Point ' + (largest.idx + 1) + ' residual Δ' + signed(largest.deltaFMhz) + ' MHz. Your edit was not applied.';
    } else {
      rejectText = 'Your edit was not applied.';
    }
  }
  return { adopt: false, rejectText: rejectText.slice(0, 256), latched: false, diagnostic };
}
