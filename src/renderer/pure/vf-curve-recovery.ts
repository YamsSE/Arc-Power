import { isValidNativeVfCurve, sameVfCurve, shouldCommitVfCurveRefresh } from './vf-curve.ts';
import type { VfCurvePoint } from './vf-curve.ts';
import type { VfCurveRange } from '../types.ts';

/** Report an actual native common-origin translation without rebasing either table. */
export function vfCurveVoltageOriginShiftMv(
  previous: VfCurvePoint[] | null,
  next: VfCurvePoint[] | null,
  range: VfCurveRange,
  battlemage: boolean,
): number | null {
  if (!battlemage || !isValidNativeVfCurve(previous, range)
    || !isValidNativeVfCurve(next, range) || previous.length !== next.length) return null;
  const before = previous.map((point) => point.voltageV * 1000);
  const after = next.map((point) => point.voltageV * 1000);
  if (![...before, ...after].every((value) => Math.abs(value - Math.round(value)) < 1e-6)) return null;
  const shift = Math.round(after[0]) - Math.round(before[0]);
  return previous.every((point, index) => point.freqMhz === next[index].freqMhz
    && Math.round(after[index]) - Math.round(before[index]) === shift) ? shift : null;
}

/** Page lifetime is independent of the generation of individual driver reads. */
export function vfCurveEditorContextIsCurrent(
  requestedDeviceId: number,
  currentDeviceId: number | null,
  requestedDeviceKey: string | null,
  currentDeviceKey: string | null,
  tuningPageActive: boolean,
  requestedPageGeneration: number,
  currentPageGeneration: number,
): boolean {
  return tuningPageActive && shouldCommitVfCurveRefresh(requestedDeviceId, currentDeviceId,
    requestedDeviceKey, currentDeviceKey, false, requestedPageGeneration, currentPageGeneration);
}

/** Preserve the last readable native table when a background read fails.
 * An absent or malformed sample does not establish that the driver changed. */
export function observeVfCurveSnapshot(
  previous: VfCurvePoint[] | null,
  next: unknown,
  range: VfCurveRange,
  allowUniformVoltageOrigin = false,
): { points: VfCurvePoint[] | null; changed: boolean } {
  if (!Array.isArray(next) || !isValidNativeVfCurve(next, range)) {
    return { points: previous, changed: false };
  }
  // Battlemage's native simplified table can translate its common voltage
  // origin between passive reads. Compare native integer-mV spacing while
  // retaining exact frequencies; do not alter displayed or submitted points.
  const nativeMillivolts = (points: VfCurvePoint[]): number[] | null => {
    const millivolts = points.map((point) => point.voltageV * 1000);
    return millivolts.every((voltage) => Math.abs(voltage - Math.round(voltage)) < 1e-6)
      ? millivolts.map(Math.round)
      : null;
  };
  const previousMv = previous && allowUniformVoltageOrigin ? nativeMillivolts(previous) : null;
  const nextMv = allowUniformVoltageOrigin ? nativeMillivolts(next) : null;
  const changed = previous !== null && (previous.length !== next.length
    || previous.some((point, index) => point.freqMhz !== next[index]?.freqMhz
      || (previousMv && nextMv
        ? previousMv[index] - previousMv[0] !== nextMv[index] - nextMv[0]
        : point.voltageV !== next[index]?.voltageV)));
  return { points: next.map((point) => ({ ...point })), changed };
}

/** Discard only the editor's pending VF payload; driver state is untouched. */
export function discardVfCurveDraft(applied: VfCurvePoint[]): {
  draft: VfCurvePoint[];
  nativeApplyDraft: null;
} {
  return { draft: applied.map((point) => ({ ...point })), nativeApplyDraft: null };
}

/** Deep-copied validated snapshot; later mutation of the source cannot leak in. */
export function snapshotVfCurve(
  points: VfCurvePoint[] | null | undefined,
  range: VfCurveRange,
): VfCurvePoint[] | null {
  return isValidNativeVfCurve(points, range) ? points.map((point) => ({ ...point })) : null;
}

/**
 * Points whose frequency or voltage differs between the requested curve
 * and the verified effective curve. Zero when the count is not computable
 * (no request, no effective curve, or mismatched lengths).
 */
export function countNormalizedVfPoints(
  requested: VfCurvePoint[] | null | undefined,
  effective: VfCurvePoint[] | null | undefined,
): number {
  if (!requested || !effective || requested.length !== effective.length) return 0;
  return requested.reduce((count, point, index) =>
    count + (point.freqMhz !== effective[index].freqMhz || point.voltageV !== effective[index].voltageV ? 1 : 0), 0);
}

/**
 * Adoption decision after a verified LIVE read-back (MD4): the verified
 * effective curve becomes BOTH the draft and the applied curve, so the
 * editor is clean with no 'Use effective' step. The requested curve is
 * retained separately, only as a dashed display-only overlay, when it
 * differs from the effective curve. Invalid effective data never
 * replaces the draft and never becomes applied.
 */
export function adoptVerifiedEffective(
  requested: VfCurvePoint[] | null,
  verified: VfCurvePoint[] | null | undefined,
  range: VfCurveRange,
): {
  draft: VfCurvePoint[] | null;
  applied: VfCurvePoint[] | null;
  requestedOverlay: VfCurvePoint[] | null;
  requestedRetained: boolean;
  normalizedPointCount: number;
  effective: VfCurvePoint[] | null;
} {
  const effective = snapshotVfCurve(verified, range);
  if (!effective) {
    return {
      draft: requested ? requested.map((p) => ({ ...p })) : null,
      applied: null,
      requestedOverlay: null,
      requestedRetained: requested !== null,
      normalizedPointCount: 0,
      effective: null,
    };
  }
  const requestedOverlay = requested && !sameVfCurve(requested, effective, 0, 0)
    ? requested.map((p) => ({ ...p }))
    : null;
  return {
    draft: effective.map((p) => ({ ...p })),
    applied: effective.map((p) => ({ ...p })),
    requestedOverlay,
    requestedRetained: requestedOverlay !== null,
    normalizedPointCount: countNormalizedVfPoints(requested, effective),
    effective,
  };
}

/** Only a verified LIVE result for this editor can clear a stale snapshot. */
export function verifiedVfCurveApplySnapshot(
  succeeded: boolean,
  responseMatchesEditor: boolean,
  readBack: unknown,
  range: VfCurveRange,
): VfCurvePoint[] | null {
  return succeeded && responseMatchesEditor && Array.isArray(readBack)
    && isValidNativeVfCurve(readBack, range)
    ? readBack.map((point) => ({ ...point }))
    : null;
}
