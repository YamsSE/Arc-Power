// Arc Power - VF-curve Auto Tuning helpers (pure, DOM-free).
//
// The VF Auto Tuning surface keeps only the decisions shared by the Undervolt
// runner and the profile/restore safety paths: the lift copy, apply
// classification, the curve-only profile shape, the restore write plan, the
// core-offset curve refusal and the restore match.
//
// VF Overclock (the per-point frequency-lift scan) was removed together with
// its planning module and runner.

import { isValidNativeVfCurve, matchesVfCurveReference, type VfCurvePoint } from './vf-curve.ts';
import type { Settings, VfCurveRange } from '../types.ts';

/**
 * A VF range the preflight can trust: finite bounds, ordered min/max and a
 * finite point ceiling of at least two. ONE predicate for the Undervolt
 * preflight, the Overclock preflight and the result apply path, so a range
 * that renders as Ready is exactly the range a write will accept.
 */
export function vfCurveRangeValid(range: VfCurveRange | null | undefined): range is VfCurveRange {
  return !!range
    && Number.isFinite(range.voltageMinV) && Number.isFinite(range.voltageMaxV)
    && Number.isFinite(range.freqMinMhz) && Number.isFinite(range.freqMaxMhz)
    && range.voltageMinV <= range.voltageMaxV && range.freqMinMhz <= range.freqMaxMhz
    && Number.isFinite(range.maxPoints) && range.maxPoints >= 2;
}

export interface VfCurveTableFacts {
  rangeOk: boolean;
  stockOk: boolean;
  liveOk: boolean;
  /** Both tables valid AND the live table is the stock reference. */
  referenceOk: boolean;
}

/**
 * ONE evaluation of the driver-owned VF table predicates.
 *
 * A missing or malformed table is never valid, and the reference check needs
 * BOTH tables valid first: it is matchesVfCurveReference (the preflight
 * contract), never the looser restore comparison.
 */
export function evaluateVfCurveTables(
  range: VfCurveRange | null | undefined,
  stock: VfCurvePoint[] | null | undefined,
  live: VfCurvePoint[] | null | undefined,
): VfCurveTableFacts {
  const rangeOk = vfCurveRangeValid(range);
  const stockOk = rangeOk && isValidNativeVfCurve(stock, range);
  const liveOk = rangeOk && isValidNativeVfCurve(live, range);
  return {
    rangeOk,
    stockOk,
    liveOk,
    referenceOk: stockOk && liveOk && matchesVfCurveReference(stock, live),
  };
}

/** Whole-table lift summary used by the Undervolt row detail. */
export function vfCurveLiftCopy(
  before: readonly VfCurvePoint[] | null | undefined,
  after: readonly VfCurvePoint[] | null | undefined,
): string {
  if (!Array.isArray(before) || !Array.isArray(after) || before.length !== after.length || before.length === 0) {
    return '';
  }
  const lifts = after.map((point, index) => Number(point.freqMhz) - Number(before[index].freqMhz));
  const lifted = lifts.filter((lift) => lift > 0).length;
  const min = Math.min(...lifts);
  const max = Math.max(...lifts);
  const prefix = lifted === lifts.length
    ? 'all ' + lifted + ' points lifted'
    : lifted + ' of ' + lifts.length + ' points lifted';
  const steep = lifts[0] > lifts[lifts.length - 1] ? ', low rungs steeper' : '';
  return prefix + ', +' + min + '...+ ' + max + ' MHz' + steep;
}

/** Compare the OC mode read-back against the pre-sweep mode. */
export function vfModeRestoreVerdict(
  observed: 'stock' | 'advanced' | string,
  target: 'stock' | 'advanced',
): { restored: boolean; message: string | null } {
  if (observed === target) return { restored: true, message: null };
  return { restored: false, message: 'OC mode read-back was ' + observed + ', expected ' + target + '.' };
}

/** True for a payload that only shifts voltages and leaves every frequency unchanged. */
export function vfIsVoltageOnlyWrite(
  requested: readonly VfCurvePoint[] | null | undefined,
  baseline: readonly VfCurvePoint[] | null | undefined,
): boolean {
  if (!Array.isArray(requested) || !Array.isArray(baseline) || requested.length !== baseline.length) return false;
  const frequencyChanged = requested.some((point, index) => point.freqMhz !== baseline[index].freqMhz);
  const voltageChanged = requested.some((point, index) => Math.abs(point.voltageV - baseline[index].voltageV) > 1e-9);
  return !frequencyChanged && voltageChanged;
}

/** A restore read may move by the documented 150 mV common origin. */
export const VF_SCAN_RESTORE_ORIGIN_TOLERANCE_V = 0.150;

/** The per-control VF result the renderer's apply envelope carries. */
export interface VfApplyResponse {
  ok?: boolean;
  /** Native error code ('readback-unstable', 'driver-noop', ...). */
  code?: string | null;
  errorCode?: string | null;
  reason?: string | null;
  silentNoop?: boolean;
  readBackEqual?: boolean;
  normalized?: boolean;
  readBackCurve?: VfCurvePoint[] | null;
  /** The native activation verdict for this write. */
  activationVerdict?: string | null;
  /** The driver-resolved top minus the requested top (MHz). */
  topDeltaMhz?: number | null;
  /** Largest absolute per-point frequency divergence (MHz). */
  maxFrequencyDeltaMhz?: number | null;
  searchAdmission?: boolean;
  originDriftMv?: number | null;
  /** The driver changed a valid curve; the read-back is its own solution. */
  driverAdjusted?: boolean | null;
  /** The native per-control message, surfaced verbatim for the row/abort. */
  message?: string | null;
}

export interface VfProfileSettings {
  vfCurve: VfCurvePoint[];
  /** The persisted reference the Profiles apply path uses. */
  vfCurveStockReference: VfCurvePoint[];
  /** Auto Tuning marker: apply/activation use the ±50 MHz adoption rule. */
  vfCurveAutoTuned: true;
  powerLimitW?: number;
  /** Display MHz for the confirmed VRAM value. */
  vramFreqOffsetGts?: number;
  fanMode: 'auto';
}

function copyCurve(points: VfCurvePoint[]): VfCurvePoint[] {
  return points.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));
}

/** The saved profile body: the verified curve, its stock reference and the
 *  safe scalar companions. No core offsets; the caller owns `ocOnBoot`. */
export function vfProfileSettings(
  verified: VfCurvePoint[],
  stockBaseline: VfCurvePoint[],
  powerLimitW: number | null | undefined = null,
  _fanMode: 'auto' = 'auto',
  vramMhz: number | null | undefined = null,
): VfProfileSettings {
  const stock = copyCurve(stockBaseline);
  const settings: VfProfileSettings = {
    vfCurve: copyCurve(verified),
    vfCurveStockReference: copyCurve(stockBaseline),
    vfCurveAutoTuned: true,
    fanMode: 'auto',
  };
  if (Number.isFinite(powerLimitW)) settings.powerLimitW = Number(powerLimitW);
  if (Number.isFinite(vramMhz)) settings.vramFreqOffsetGts = Number(vramMhz);
  return settings;
}

/**
 * Turn the runner's display-unit profile into the persisted Settings payload:
 * the curves ride unchanged and the power limit is converted to the RAW store
 * unit by the caller's converter. Never emits core offsets.
 */
export function vfProfileSaveSettings(
  settings: Partial<Settings>,
  toRawWatts: (watts: number) => number,
  toRawVram: (mhz: number) => number = (mhz) => mhz,
): Settings {
  const payload: Settings = { fanMode: 'auto', vfCurveAutoTuned: true } as Settings;
  if (Array.isArray(settings.vfCurve) && settings.vfCurve.length >= 2) {
    payload.vfCurve = copyCurve(settings.vfCurve);
  }
  const stock = Array.isArray(settings.vfCurveStockReference) && settings.vfCurveStockReference.length >= 2
    ? settings.vfCurveStockReference
    : Array.isArray(settings.vfCurveBaseline) && settings.vfCurveBaseline.length >= 2
      ? settings.vfCurveBaseline
      : null;
  if (stock) payload.vfCurveStockReference = copyCurve(stock);
  if (Number.isFinite(settings.powerLimitW)) {
    const raw = Number(toRawWatts(Number(settings.powerLimitW)));
    if (Number.isFinite(raw)) payload.powerLimitW = raw;
  }
  if (Number.isFinite(settings.vramFreqOffsetGts)) {
    const raw = Number(toRawVram(Number(settings.vramFreqOffsetGts)));
    if (Number.isFinite(raw)) payload.vramFreqOffsetGts = raw;
  }
  return payload;
}

/** The absolute single-key reset-to-default restore write. */
export function vfRestoreResetSettings(curve: VfCurvePoint[]): Settings {
  return { vfCurve: copyCurve(curve), vfCurveResetToDefault: true } as Settings;
}

export interface VfCurveRestoreWrite {
  /** The live curve already equals the captured curve; no write is needed. */
  satisfied: boolean;
  /** The core offsets that must be zeroed before the driver accepts a curve. */
  clearOffsets: Settings;
  /** The absolute curve write (never a reset-to-default), or null. */
  write: Settings | null;
}

/**
 * Plan the write that puts a captured pre-run curve back EXACTLY.
 *
 * A core Auto Tuning run never writes a curve, so its restore must return the
 * captured curve itself, sent as an absolute curve whose reference is the
 * current LIVE curve. `vfCurveResetToDefault` is deliberately absent: that
 * flag makes the driver write its own STOCK curve and is only valid for a run
 * that actually wrote a curve.
 */
export function vfCurveRestoreWrite(
  curve: readonly VfCurvePoint[] | null | undefined,
  live: {
    vfCurve?: readonly VfCurvePoint[] | null;
    gpuFreqOffsetMhz?: number | null;
    gpuVoltOffsetV?: number | null;
  } | null,
): VfCurveRestoreWrite {
  const target = Array.isArray(curve) && curve.length >= 2 ? copyCurve(curve) : null;
  if (!target || !live) return { satisfied: false, clearOffsets: {}, write: null };
  const liveCurve = Array.isArray(live.vfCurve) && live.vfCurve.length >= 2
    ? copyCurve(live.vfCurve)
    : null;
  if (vfRestoreMatches(liveCurve, target)) return { satisfied: true, clearOffsets: {}, write: null };
  const clearOffsets: Settings = {};
  const frequency = Number(live.gpuFreqOffsetMhz ?? 0);
  const voltage = Number(live.gpuVoltOffsetV ?? 0);
  if (Number.isFinite(frequency) && Math.abs(frequency) > 1e-9) clearOffsets.gpuFreqOffsetMhz = 0;
  if (Number.isFinite(voltage) && Math.abs(voltage) > 1e-9) clearOffsets.gpuVoltOffsetV = 0;
  // UD1 validated restore path: this plan is the ONLY renderer emitter
  // of vfCurveRestoreWrite. The marker rides the exact restore shape
  // (curve, plus the current-LIVE baseline reference when one was read);
  // every validator downstream re-checks that shape and fails closed on
  // any manual/profile-shaped payload carrying it.
  const write: Settings = liveCurve
    ? { vfCurve: target, vfCurveBaseline: liveCurve, vfCurveRestoreWrite: true }
    : { vfCurve: target, vfCurveRestoreWrite: true };
  return { satisfied: false, clearOffsets, write };
}

export interface CoreOffsetCurveRefusal {
  code: 'vf-curve-custom';
  message: string;
}

/**
 * Core Offset and the VF curve share ONE driver tuning surface: a non-zero
 * `gpuFreqOffsetMhz` re-solves the whole curve (live: 3210 -> 3360 MHz with
 * +150 MHz). A custom curve therefore cannot survive a core sweep, so the core
 * sweep only starts from the driver's STOCK curve.
 *
 * Refuses only on a readable divergence; an unreadable curve is left to the
 * existing preflight instead of blocking GPUs without VF telemetry.
 */
export function coreOffsetCurveRefusal(
  stock: readonly VfCurvePoint[] | null | undefined,
  live: readonly VfCurvePoint[] | null | undefined,
): CoreOffsetCurveRefusal | null {
  if (!Array.isArray(stock) || stock.length < 2 || !Array.isArray(live) || live.length < 2) return null;
  if (vfRestoreMatches(live, stock)) return null;
  return {
    code: 'vf-curve-custom',
    message: 'Custom VF curve blocks Core Offset. Reset the curve to stock first.',
  };
}

/**
 * True when two curves have the same SHAPE: identical frequencies and
 * identical relative voltage spacing, regardless of the common voltage
 * origin. This mirrors the native silent-no-op shape test (shape_key in
 * vf_apply.rs): when the driver returns driver-noop it is saying the LIVE
 * shape already equals the requested shape, so a shape-equal read-back is
 * the already-live curve - accepted as applied - while any other
 * read-back is a genuinely divergent curve that must not be credited.
 */
export function vfCurveShapeMatches(
  live: VfCurvePoint[] | null | undefined,
  requested: VfCurvePoint[] | null | undefined,
): boolean {
  if (!Array.isArray(live) || !Array.isArray(requested) || live.length < 2 || live.length !== requested.length) return false;
  const milli = (value: number): number => Math.round(value * 1000);
  const liveBase = Number(live[0]?.voltageV);
  const requestedBase = Number(requested[0]?.voltageV);
  if (!Number.isFinite(liveBase) || !Number.isFinite(requestedBase)) return false;
  return requested.every((point, index) => {
    const other = live[index];
    return Number.isFinite(point?.voltageV) && Number.isFinite(point?.freqMhz)
      && Number.isFinite(other?.voltageV) && Number.isFinite(other?.freqMhz)
      && milli(other.freqMhz) === milli(point.freqMhz)
      && milli(other.voltageV - liveBase) === milli(point.voltageV - requestedBase);
  });
}
/** The Auto Tuning search adoption allowance (MHz), mirroring
 * VF_SEARCH_ADOPTION_MHZ in the native apply: a driver re-solve whose
 * per-point frequencies stay within this of the request is the driver's
 * own solution for that request, not a divergent curve. */
export const VF_SEARCH_ADOPTION_MHZ = 50;

/**
 * True when readBack is within the search adoption allowance of the
 * requested curve (per-point frequency deltas and top delta). This is the
 * acceptance the native silent-no-op path skips: the driver kept its own
 * re-solved LIVE shape, which is an adopted solution of the request -
 * already live - and must never be reported as an ignored edit. A stock
 * (or otherwise divergent) read-back is far outside the allowance.
 *
 * Deliberately STRICTER than native search admission, which judges the
 * resolved top only and accepts downward re-solves (e.g. top -120 MHz)
 * for candidate writes: those writes are judged by the clock-hold test,
 * but an already-live no-op accepted here becomes the saved curve, so a
 * per-point bound is required to tell an adopted re-solve from a stock
 * or otherwise divergent curve whose top merely sits below the request.
 * This never loosens beyond native: every accepted curve is also within
 * the native top allowance.
 */
export function vfCurveWithinAdoption(
  requested: VfCurvePoint[] | null | undefined,
  readBack: VfCurvePoint[] | null | undefined,
): boolean {
  if (!Array.isArray(requested) || !Array.isArray(readBack) || requested.length < 2 || readBack.length !== requested.length) return false;
  const topOf = (curve: VfCurvePoint[]): number => Math.max(...curve.map((point) => Number(point.freqMhz)));
  const topDelta = topOf(readBack) - topOf(requested);
  if (!Number.isFinite(topDelta) || topDelta > VF_SEARCH_ADOPTION_MHZ) return false;
  return requested.every((point, index) => {
    const other = readBack[index];
    return Number.isFinite(point?.freqMhz) && Number.isFinite(other?.freqMhz)
      && Math.abs(other.freqMhz - point.freqMhz) <= VF_SEARCH_ADOPTION_MHZ + 1e-9;
  });
}
/** True when the live curve is the restore target up to the documented
 * 150 mV COMMON voltage origin shift; frequencies must match exactly. */
export function vfRestoreMatches(
  live: VfCurvePoint[] | null | undefined,
  restore: VfCurvePoint[] | null | undefined,
): boolean {
  if (!Array.isArray(live) || !Array.isArray(restore) || live.length < 2 || live.length !== restore.length) return false;
  const shift = Number(live[0]?.voltageV) - Number(restore[0]?.voltageV);
  if (!Number.isFinite(shift) || Math.abs(shift) > VF_SCAN_RESTORE_ORIGIN_TOLERANCE_V + 1e-9) return false;
  return restore.every((point, index) => {
    const other = live[index];
    return Number.isFinite(point?.voltageV) && Number.isFinite(point?.freqMhz)
      && Number.isFinite(other?.voltageV)
      && other.freqMhz === point.freqMhz
      && Math.abs((other.voltageV - point.voltageV) - shift) <= 1e-6;
  });
}
