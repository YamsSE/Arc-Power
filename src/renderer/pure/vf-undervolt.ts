// Arc Power - curve-based VF Undervolt planning (pure, DOM-free).
//
// Undervolt walks the anchor rung downward: k*, k*−1, ... Each candidate lifts
// the candidate rung and every rung above it to the NEXT stock frequency, so
// the same sustained clock is asked from lower-voltage rungs. The walk is
// bounded by the voltage reduction (~-100 mV), the rung floor and a hard
// candidate cap. There is no scalar voltage offset and no OC ladder/bisection
// in this mode.

import type { VfCurvePoint } from './vf-curve.ts';
import { vfUndervoltCandidates, type VfUndervoltCandidate } from './vf-voltage.ts';

/** Fast candidate window and final validation timings. */
export const VF_UNDERVOLT_SETTLE_SEC = 3;
export const VF_UNDERVOLT_WINDOW_SEC = 8;
export const VF_UNDERVOLT_VALIDATION_SEC = 60;
/** Stop adding candidates once this much voltage has been removed. */
export const VF_UNDERVOLT_TARGET_MV = 100;
/** Hard cap so a pathological curve cannot run forever. */
export const VF_UNDERVOLT_MAX_CANDIDATES = 5;
export const VF_UNDERVOLT_BASELINE_ROWS = 1;

export type VfUndervoltRowKind = 'baseline' | 'candidate' | 'vram' | 'validation';

export interface VfUndervoltRow {
  id: string;
  kind: VfUndervoltRowKind;
  offset: number | null;
  /** Display MHz for a VRAM step row; null for every other kind. */
  vramMhz: number | null;
  seconds: number;
  label: string;
}

/** Only rows that actually run in Undervolt mode. */
export function buildVfUndervoltPlan(
  candidateCount = VF_UNDERVOLT_MAX_CANDIDATES,
  vramSteps: readonly number[] = [],
): VfUndervoltRow[] {
  const rows: VfUndervoltRow[] = [];
  for (let index = 0; index < VF_UNDERVOLT_BASELINE_ROWS; index += 1) {
    rows.push({ id: 'baseline-' + (index + 1), kind: 'baseline', offset: null,
      vramMhz: null, seconds: VF_UNDERVOLT_WINDOW_SEC, label: 'Baseline ' + (index + 1) });
  }
  const count = Math.max(1, Math.floor(candidateCount));
  for (let index = 0; index < count; index += 1) {
    rows.push({ id: 'uv-' + index, kind: 'candidate', offset: -index,
      vramMhz: null, seconds: VF_UNDERVOLT_WINDOW_SEC,
      label: 'UV −' + Math.min(100, (index + 1) * 20) + ' mV' });
  }
  for (const value of vramSteps) {
    rows.push({ id: 'vram-' + value, kind: 'vram', offset: null,
      vramMhz: value, seconds: VF_UNDERVOLT_WINDOW_SEC, label: 'VRAM ' + Math.round(value) + ' MHz' });
  }
  rows.push({ id: 'validation', kind: 'validation', offset: null,
    vramMhz: null, seconds: VF_UNDERVOLT_VALIDATION_SEC, label: 'Validation 60 s' });
  return rows;
}

export function vfUndervoltCandidatesFor(
  stock: readonly VfCurvePoint[],
  anchor: number,
  range?: { freqMinMhz: number; freqMaxMhz: number } | null,
  referenceMhz?: number | null,
): VfUndervoltCandidate[] {
  return vfUndervoltCandidates(stock, anchor, VF_UNDERVOLT_MAX_CANDIDATES, range, referenceMhz);
}

/** Session budget: baselines + candidates + VRAM steps + up to three 60 s
 *  validations (top tuple plus two distinct step-down tuples) + apply margin. */
export function vfUndervoltSessionSeconds(
  candidateCount = VF_UNDERVOLT_MAX_CANDIDATES,
  vramStepCount = 0,
): number {
  const count = Math.max(1, Math.floor(candidateCount));
  const vram = Math.max(0, Math.floor(vramStepCount));
  const seconds = 2 * VF_UNDERVOLT_WINDOW_SEC
    + count * (VF_UNDERVOLT_SETTLE_SEC + VF_UNDERVOLT_WINDOW_SEC + 4)
    + vram * (VF_UNDERVOLT_SETTLE_SEC + VF_UNDERVOLT_WINDOW_SEC + 4)
    + 3 * VF_UNDERVOLT_VALIDATION_SEC + 30;
  return Math.min(900, seconds);
}
