import { isValidNativeVfCurve } from './vf-curve.ts';
import type { VfCurvePoint } from './vf-curve.ts';
import type { VfCurveRange } from '../types.ts';

/** Stable display domain: the native range itself, anchored to the stable
 * reference. A passive uniform LIVE origin translation never moves the
 * domain, ticks, or handles; only explicit edits/verified adoption move
 * plotted points. The `anchor`/`live` arguments are retained for caller
 * compatibility and deliberately do not shift the domain. */
export function vfCurveVoltageViewport(anchor: VfCurvePoint[] | null, live: VfCurvePoint[] | null,
  range: VfCurveRange, battlemage: boolean): { voltageMinV: number; voltageMaxV: number } {
  void anchor;
  void live;
  void battlemage;
  void isValidNativeVfCurve;
  return { voltageMinV: range.voltageMinV, voltageMaxV: range.voltageMaxV };
}