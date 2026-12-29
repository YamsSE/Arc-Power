// Arc Power - VF voltage/frequency mapping and curve-only VF planning.
//
// The driver accepts frequencies at stock voltage rungs, not arbitrary curve
// voltages. A +30 mV intent is therefore expressed as the frequency that the
// STOCK table already allows at that higher voltage, capped by the next rung so
// the curve stays monotone. Undervolt walks the anchor rung downward and lifts
// the rungs above it to the next stock frequency.

import type { VfCurvePoint } from './vf-curve.ts';

export interface VfFrequencyRange {
  freqMinMhz: number;
  freqMaxMhz: number;
}

function finite(value: unknown): number | null {
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

/** Piecewise-linear voltage at a frequency from a VF table (clamped ends). */
export function vfVoltageAt(curve: readonly VfCurvePoint[] | null | undefined, freqMhz: number): number | null {
  if (!Array.isArray(curve) || curve.length < 2 || !Number.isFinite(freqMhz)) return null;
  const first = curve[0];
  if (freqMhz <= Number(first.freqMhz)) return Number(first.voltageV);
  for (let i = 1; i < curve.length; i += 1) {
    const a = curve[i - 1];
    const b = curve[i];
    if (freqMhz <= Number(b.freqMhz)) {
      const span = Number(b.freqMhz) - Number(a.freqMhz);
      if (span <= 0) return Number(b.voltageV);
      const t = (freqMhz - Number(a.freqMhz)) / span;
      return Number(a.voltageV) + (Number(b.voltageV) - Number(a.voltageV)) * t;
    }
  }
  return Number(curve[curve.length - 1].voltageV);
}

/** Piecewise-linear frequency at a voltage from a VF table (clamped ends). */
export function vfFrequencyAtVoltage(curve: readonly VfCurvePoint[] | null | undefined, voltageV: number): number | null {
  if (!Array.isArray(curve) || curve.length < 2 || !Number.isFinite(voltageV)) return null;
  const first = curve[0];
  if (voltageV <= Number(first.voltageV)) return Number(first.freqMhz);
  for (let i = 1; i < curve.length; i += 1) {
    const a = curve[i - 1];
    const b = curve[i];
    if (voltageV <= Number(b.voltageV)) {
      const span = Number(b.voltageV) - Number(a.voltageV);
      if (span <= 0) return Number(b.freqMhz);
      const t = (voltageV - Number(a.voltageV)) / span;
      return Number(a.freqMhz) + (Number(b.freqMhz) - Number(a.freqMhz)) * t;
    }
  }
  return Number(curve[curve.length - 1].freqMhz);
}

/** Stock voltage at a frequency, in whole mV. */
export function vfStockVoltageAtMv(stock: readonly VfCurvePoint[], freqMhz: number): number | null {
  const value = vfVoltageAt(stock, freqMhz);
  return value === null ? null : Math.round(value * 1000);
}

/**
 * Derived dV = v_stock(f_ref) - v_curve(f_ref), in whole mV. POSITIVE means the
 * curve sits BELOW stock at the reference clock (an undervolt reduction) - the
 * sign the Undervolt walk compares against its positive mV targets - and a
 * negative value means the curve sits above stock. User-facing Undervolt copy
 * negates it (see compareUvResult and tuningFinishedUndervolt).
 */
export function vfDerivedVoltageDeltaMv(
  stock: readonly VfCurvePoint[],
  curve: readonly VfCurvePoint[],
  fRefMhz: number,
): number | null {
  const stockV = vfVoltageAt(stock, fRefMhz);
  const curveV = vfVoltageAt(curve, fRefMhz);
  if (stockV === null || curveV === null) return null;
  return Math.round((stockV - curveV) * 1000);
}

function copyCurve(curve: readonly VfCurvePoint[]): VfCurvePoint[] {
  return curve.map((point) => ({ voltageV: Number(point.voltageV), freqMhz: Number(point.freqMhz) }));
}

/**
 * Express a voltage increase as frequencies at the stock rungs.
 *
 * Each rung keeps its stock voltage; its frequency becomes the stock frequency
 * at voltage+deltaV, capped by the next rung's stock frequency (or the device
 * maximum for the top rung). The result is non-decreasing and never raises a
 * rung above the next rung's ceiling.
 */
export function vfVoltageLiftCurve(
  stock: readonly VfCurvePoint[],
  deltaV: number,
  range?: VfFrequencyRange | null,
): VfCurvePoint[] {
  if (!Array.isArray(stock) || stock.length < 2 || !(deltaV > 0)) return copyCurve(stock);
  const out: VfCurvePoint[] = [];
  for (let index = 0; index < stock.length; index += 1) {
    const point = stock[index];
    const target = vfFrequencyAtVoltage(stock, Number(point.voltageV) + deltaV);
    const next = stock[index + 1];
    const cap = next
      ? Number(next.freqMhz)
      : Math.max(Number(point.freqMhz), finite(range?.freqMaxMhz) ?? Number(point.freqMhz));
    const floor = Math.max(Number(point.freqMhz), out[index - 1]?.freqMhz ?? Number(point.freqMhz));
    const frequency = Math.max(floor, Math.min(target ?? floor, cap));
    out.push({ voltageV: Number(point.voltageV), freqMhz: Math.round(frequency) });
  }
  return out;
}

/** The anchor is the LAST stock rung at or below the observed sustained clock. */
export function vfUndervoltAnchor(stock: readonly VfCurvePoint[], observedMhz: number): number {
  if (!Array.isArray(stock) || stock.length < 2) return 0;
  let anchor = 0;
  for (let i = 0; i < stock.length - 1; i += 1) {
    const here = Number(stock[i].freqMhz);
    const next = Number(stock[i + 1].freqMhz);
    if (here <= observedMhz + 1e-9 && next > here) anchor = i;
  }
  return anchor;
}

export interface VfUndervoltCandidate {
  offset: number;
  curve: VfCurvePoint[];
  /** The cumulative reduction this candidate aimed for (20, 40, ... mV). */
  targetMv: number;
  /** The table-derived reduction actually represented (may be below target). */
  realisedMv: number;
  /** True when the table could not represent the full target step. */
  bestAvailable: boolean;
}

export const VF_UNDERVOLT_TARGETS_MV = [20, 40, 60, 80, 100] as const;

function buildSteepeningCurve(
  stock: readonly VfCurvePoint[],
  scaleMhz: number,
  range?: VfFrequencyRange | null,
): VfCurvePoint[] {
  const groups = [...new Set(stock.map((point) => Number(point.freqMhz)))].sort((a, b) => a - b);
  const groupCount = Math.max(1, groups.length);
  const maxFreq = range && Number.isFinite(range.freqMaxMhz)
    ? Number(range.freqMaxMhz) : Number.POSITIVE_INFINITY;
  const curve = stock.map((point) => {
    const group = groups.indexOf(Number(point.freqMhz));
    const steep = 1 + (groupCount - 1 - Math.max(0, group)) / groupCount;
    return {
      voltageV: Number(point.voltageV),
      freqMhz: Number(point.freqMhz) + Math.max(1, Math.round(scaleMhz * steep)),
    };
  });
  for (let index = curve.length - 1; index >= 0; index -= 1) {
    const cap = index === curve.length - 1 ? maxFreq : curve[index + 1].freqMhz;
    curve[index].freqMhz = Math.min(curve[index].freqMhz, cap);
  }
  for (let index = curve.length - 2; index >= 0; index -= 1) {
    if (stock[index].freqMhz === stock[index + 1].freqMhz) {
      curve[index].freqMhz = curve[index + 1].freqMhz;
    }
  }
  return curve;
}

/**
 * Cumulative 20 mV steps toward -100 mV. Each candidate is a STEEPENING lift
 * of the whole table; the scale is searched so the table-derived reduction at
 * the reference clock hits the target. Plateau points move together and the
 * top-down cap keeps the table monotone. A table that cannot represent the
 * target returns the largest representable step with bestAvailable=true.
 */
export function vfUndervoltCandidates(
  stock: readonly VfCurvePoint[],
  anchor: number,
  maxCandidates: number = VF_UNDERVOLT_TARGETS_MV.length,
  range?: VfFrequencyRange | null,
  referenceMhz?: number | null,
  stepMhz = 10,
  targetsMv: readonly number[] = VF_UNDERVOLT_TARGETS_MV,
): VfUndervoltCandidate[] {
  if (!Array.isArray(stock) || stock.length < 2 || targetsMv.length === 0) return [];
  const k = Math.max(0, Math.min(Math.floor(anchor), stock.length - 1));
  if (k + 1 >= stock.length) return [];
  const count = Math.max(1, Math.min(targetsMv.length, Math.floor(maxCandidates)));
  const reference = Number.isFinite(referenceMhz as number)
    ? Number(referenceMhz)
    : Number(stock[Math.min(k + 1, stock.length - 1)]?.freqMhz ?? stock[k].freqMhz);
  const maxScale = Math.max(stepMhz, Math.max(0, (range?.freqMaxMhz ?? stock[stock.length - 1].freqMhz)
    - stock[0].freqMhz) * 2);
  const out: VfUndervoltCandidate[] = [];
  for (let index = 0; index < count; index += 1) {
    const targetMv = targetsMv[index];
    let low = 1;
    let high = maxScale;
    let best: { curve: VfCurvePoint[]; realised: number } | null = null;
    for (let iteration = 0; iteration < 32; iteration += 1) {
      const mid = (low + high) / 2;
      const curve = buildSteepeningCurve(stock, mid, range);
      const realised = vfDerivedVoltageDeltaMv(stock, curve, reference) ?? 0;
      if (realised >= targetMv) {
        best = { curve, realised };
        high = mid;
      } else {
        low = mid;
      }
    }
    const curve = best?.curve ?? buildSteepeningCurve(stock, maxScale, range);
    const realised = best?.realised ?? (vfDerivedVoltageDeltaMv(stock, curve, reference) ?? 0);
    if (curve.some((point, i) => point.freqMhz <= stock[i].freqMhz)) break;
    if (curve.some((point, i) => i > 0 && point.freqMhz < curve[i - 1].freqMhz)) break;
    out.push({ offset: index, curve, targetMv, realisedMv: realised, bestAvailable: realised < targetMv });
  }
  return out;
}
