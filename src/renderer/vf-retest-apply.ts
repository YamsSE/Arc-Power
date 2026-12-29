// Arc Power - the verified-curve re-apply of an explicit crash-recovery
// retest (DOM-free, dependency-injected so the journal ordering and every
// native-envelope invariant are testable without a GPU).
//
// The write is only ever the curve the last run VERIFIED, and it is never
// credited from the request: the native read-back must prove it, the cleanup
// latch is recorded from the same envelope the Undervolt runner reads, and a
// cleanup-pending result is a protection stop - never a driver refusal.

import { isValidNativeVfCurve, type VfCurvePoint } from './pure/vf-curve.ts';
import { vfCurveShapeMatches, vfCurveWithinAdoption } from './pure/vf-scan.ts';
import { recordVfCleanupFromEnvelope, type VfDiagnostic } from './pure/vf-apply-outcome.ts';
import type { VfCurveRange } from './types.ts';

/** The projected fields of one native curve write (the modal's vfResultResponse). */
export interface VerifiedCurveEnvelope {
  ok?: boolean;
  code?: string | null;
  message?: string | null;
  readBackCurve?: VfCurvePoint[] | null;
  silentNoop?: boolean | null;
  driverAdjusted?: boolean | null;
  cleanupPending?: boolean | null;
  deviceKey?: string | null;
  vfDiagnostic?: VfDiagnostic | null;
}

export interface VerifiedCurveApplyInput {
  /** The verified curve this retest re-applies. */
  requested: VfCurvePoint[];
  /** The live curve before the write (the restore target). */
  live: VfCurvePoint[];
  /** Live VF range; null when the host published none (shape check only). */
  range: VfCurveRange | null;
  deviceKey: string | null;
  /** The native write, already bounded by the caller's deadline. */
  write(requested: VfCurvePoint[], live: VfCurvePoint[]): Promise<VerifiedCurveEnvelope>;
  /** Durable journal writer. `verifiedCurve` is the only curve the record may
   *  claim as verified; the caller owns the stock/restore curves. */
  journal(phase: 'applying' | 'soaking', verifiedCurve: VfCurvePoint[]): Promise<void>;
}

export type VerifiedCurveApplyResult =
  | { ok: true; applied: VfCurvePoint[] }
  | { ok: false; kind: 'cleanup-pending' | 'refused' | 'unverified'; message: string };

const cloneCurve = (curve: readonly VfCurvePoint[]): VfCurvePoint[] =>
  curve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));

/**
 * The read-back is the driver's own curve for this write: a native table of
 * the requested length that is either the requested SHAPE (a no-op that kept
 * the already-live shape) or within the documented search adoption allowance
 * (the driver's re-solve). A stock or otherwise divergent curve is neither.
 */
export function verifiedCurveReadBack(
  requested: VfCurvePoint[],
  readBack: VfCurvePoint[] | null | undefined,
  range: VfCurveRange | null,
): readBack is VfCurvePoint[] {
  if (!Array.isArray(readBack) || readBack.length !== requested.length) return false;
  if (range && !isValidNativeVfCurve(readBack, range)) return false;
  return vfCurveShapeMatches(readBack, requested) || vfCurveWithinAdoption(requested, readBack);
}

/**
 * Journal the restore target, write the verified curve and journal the
 * READ-BACK as verified only after the native envelope proves it.
 */
export async function applyVerifiedCurveWrite(
  input: VerifiedCurveApplyInput,
): Promise<VerifiedCurveApplyResult> {
  // The pre-apply record never claims the REQUEST as verified: the live curve
  // is the last proven state, and the caller's restore target carries it.
  await input.journal('applying', cloneCurve(input.live));
  const envelope = await input.write(cloneCurve(input.requested), cloneCurve(input.live));
  const key = envelope.deviceKey ?? input.deviceKey;
  // The SAME latch record the Undervolt runner keeps: first failure wins, an
  // absent boolean never clears it, and only a verified stock recovery does.
  recordVfCleanupFromEnvelope({
    ok: envelope.ok === true,
    errorCode: envelope.code ?? undefined,
    vfDiagnostic: envelope.vfDiagnostic ?? null,
    deviceKey: key,
    cleanupPending: envelope.cleanupPending ?? undefined,
  }, key);
  const cleanupPending = envelope.cleanupPending === true
    || envelope.vfDiagnostic?.code === 'VF_CLEANUP_PENDING'
    || envelope.code === 'VF_CLEANUP_PENDING'
    || envelope.code === 'cleanup-pending';
  if (cleanupPending) {
    // Protection stop: the native state is blocked until a verified stock
    // recovery, so this is not a refusal of the candidate and is never retried.
    return {
      ok: false, kind: 'cleanup-pending',
      message: 'VF cleanup is pending after the verified curve write; this was not a driver '
        + 'refusal. Verified stock recovery is required before retrying.',
    };
  }
  if (!envelope.ok) {
    return {
      ok: false, kind: 'refused',
      message: envelope.message ?? 'The driver refused the verified VF curve.',
    };
  }
  const readBack = envelope.readBackCurve ?? null;
  // Captured before the predicate narrows the false branch to null.
  const readBackPoints = Array.isArray(readBack) ? readBack.length : null;
  if (!verifiedCurveReadBack(input.requested, readBack, input.range)) {
    return {
      ok: false, kind: 'unverified',
      message: 'The VF read-back does not prove the verified curve was applied ('
        + (readBackPoints === null ? 'no curve' : readBackPoints + ' points') + ').',
    };
  }
  // Only the read-back may be recorded as verified - never the request.
  await input.journal('soaking', cloneCurve(readBack));
  return { ok: true, applied: cloneCurve(readBack) };
}
