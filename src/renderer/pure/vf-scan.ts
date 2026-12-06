// Arc Power - VF-curve Auto Tuning scan planning (pure, DOM-free).
//
// One continuous Stability session drives the whole scan: each candidate point
// is raised in integer-MHz steps, applied as ONE complete curve write, then
// observed for a short window. A driver-normalized read-back is adopted when
// it advances the curve within the caps; a conservative step-back handles a
// refused or remapped request. No per-point writes, no point-count changes, no
// mixed scalar payloads.
//
// P1 exposes only the pure decisions (selection, targets, trials, apply
// classification, coverage, profile/restore predicates and the budget); the
// runner consumes them in P2.

import { isValidNativeVfCurve, type VfCurvePoint } from './vf-curve.ts';
import type { Settings, VfCurveRange } from '../types.ts';

/** At most four points are scanned per run. */
export const VF_SCAN_MAX_POINTS = 16;
/** PL, STOCK baseline, the curve-only +30 mV lift and the combined validation. */
export const VF_OVERCLOCK_FIXED_ROWS = 4;
/** The denominator the VF Overclock dial and runner share. */
export function vfOverclockRowCount(pointCount: number, vramStepCount: number): number {
  return VF_OVERCLOCK_FIXED_ROWS + Math.max(0, Math.floor(Number(pointCount) || 0))
    + Math.max(0, Math.floor(Number(vramStepCount) || 0));
}
/** A point may advance by at most four steps inside its own cap. */
export const VF_SCAN_POINT_STEPS = 4;
/** Whole-scan step ceiling (applies, not soaks). */
export const VF_SCAN_MAX_STEPS = 20;
/** Fast, continuous-session windows. */
export const VF_SCAN_SETTLE_SEC = 3;
export const VF_SCAN_STEP_SOAK_SEC = 8;
export const VF_SCAN_FINAL_SOAK_SEC = 60;
export const VF_SCAN_BUDGET_SEC = 600;
export const VF_SCAN_MAX_WRITES = 32;
export const VF_SCAN_ABORT_TEMP_C = 85;
/** The +30 mV intent is expressed as a frequency lift on the curve. */
export const VF_SCAN_CURVE_LIFT_V = 0.030;
/** VF Overclock target ceiling; the device maximum still wins when lower. */
export const VF_SCAN_TARGET_MHZ = 3350;

/** Whole-table lift summary used by the OC/UV row detail. */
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
  return prefix + ', +' + min + '…+' + max + ' MHz' + steep;
}

/** Compare the OC mode read-back against the pre-sweep mode. */
export function vfModeRestoreVerdict(
  observed: 'stock' | 'advanced' | string,
  target: 'stock' | 'advanced',
): { restored: boolean; message: string | null } {
  if (observed === target) return { restored: true, message: null };
  return { restored: false, message: 'OC mode: read-back ' + observed + ' != ' + target + '.' };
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

/** Classify a point/validation window health delta: TDR is hard, artifact/WHEA is soft when asked. */
export type VfHealthVerdict = 'soft' | 'hard' | null;
export function vfHealthVerdict(
  health: { tdrCount: number; artifactErrorCount: number; wheaCount: number },
  softHealth: boolean,
): VfHealthVerdict {
  if (health.tdrCount > 0) return 'hard';
  if (health.artifactErrorCount > 0 || health.wheaCount > 0) return softHealth ? 'soft' : 'hard';
  return null;
}

/** The retest row copy for a reverted VF point. */
export function vfPointRetestLabel(pointIndex: number, stepDown = 0): string {
  return 'Retest 60 s · point #' + (Math.max(0, Math.floor(pointIndex)) + 1)
    + (stepDown > 0 ? ' (step-down ' + stepDown + ')' : '');
}

/** Step-local point-window copy shared by the runner and tests. */
export type VfPointHealthCause = 'artifact' | 'whea' | 'threshold' | 'health';

export function vfPointHealthHeadline(cause: VfPointHealthCause, voltageMv: number): string {
  const at = Math.round(voltageMv) + ' mV';
  const tail = ' — reverting the curve and continuing with the next point.';
  if (cause === 'artifact') return 'Artifact spotted at ' + at + tail;
  if (cause === 'whea') return 'WHEA error at ' + at + tail;
  if (cause === 'threshold') return 'Threshold breach at ' + at + tail;
  return 'Hardware event at ' + at + tail;
}

/** A restore read may move by the documented 150 mV common origin. */
export const VF_SCAN_RESTORE_ORIGIN_TOLERANCE_V = 0.150;

export type VfScanSkipReason = 'plateau' | 'cap';

export interface VfScanPoint {
  pointIndex: number;
  voltageV: number;
  startFreqMhz: number;
  capFreqMhz: number;
  /** Present on every rung; plateau/cap rows stay in the plan as skipped. */
  skipReason: VfScanSkipReason | null;
}

export interface VfScanSelectOptions {
  maxPoints?: number;
  stepMhz?: number;
}

/** The device's own frequency grid (10 MHz on the B580). */
export function vfScanStepMhz(range: VfCurveRange): number {
  return Math.max(10, Number.isFinite(range?.frequencyStepMhz) ? Number(range.frequencyStepMhz) : 10);
}

/**
 * The per-point frequency ceiling: the NEXT stock vertex (the curve must stay
 * non-decreasing) and the device maximum. There is no fixed +40 MHz cap.
 */
export function vfScanPointCapMhz(stock: VfCurvePoint[], range: VfCurveRange, pointIndex: number): number {
  const current = stock[pointIndex];
  const next = stock[pointIndex + 1];
  // A plateau rung shares its frequency with the next rung; when an explicit
  // target sits above the stock top, the plateau may lift together up to the
  // target/device cap. Non-plateau rungs still cap at the next vertex.
  const plateau = !next || !(next.freqMhz > current.freqMhz);
  const nextCap = plateau
    ? Math.min(range.freqMaxMhz, VF_SCAN_TARGET_MHZ)
    : next.freqMhz;
  return Math.min(nextCap, range.freqMaxMhz, VF_SCAN_TARGET_MHZ);
}

/** The whole-scan frequency budget: the device range above the first vertex. */
export function vfScanTotalCapMhz(stock: VfCurvePoint[], range: VfCurveRange): number {
  if (!Array.isArray(stock) || stock.length === 0 || !Number.isFinite(stock[0]?.freqMhz)) return 0;
  return Math.max(0, range.freqMaxMhz - stock[0].freqMhz);
}

/**
 * Candidate points, highest stock voltage first (the most headroom per mV).
 * The terminal plateau is excluded: a point whose next vertex is not above it
 * cannot advance without breaking the non-decreasing curve.
 */
export function selectVfScanPoints(
  stock: VfCurvePoint[] | null | undefined,
  range: VfCurveRange,
  options: VfScanSelectOptions = {},
): VfScanPoint[] {
  if (!Array.isArray(stock) || !isValidNativeVfCurve(stock, range)) return [];
  const step = Math.max(1, Number(options.stepMhz ?? vfScanStepMhz(range)));
  const maxPoints = Math.max(1, Math.min(VF_SCAN_MAX_POINTS, Math.floor(Number(options.maxPoints ?? VF_SCAN_MAX_POINTS))));
  const candidates: VfScanPoint[] = [];
  for (let index = 0; index < stock.length; index += 1) {
    const current = stock[index];
    const next = stock[index + 1];
    const capFreqMhz = vfScanPointCapMhz(stock, range, index);
    candidates.push({
      pointIndex: index,
      voltageV: current.voltageV,
      startFreqMhz: current.freqMhz,
      capFreqMhz,
      // Every rung is always part of the run; a rung with no representable
      // lift still gets a measured window (the runner reports the clamp).
      skipReason: null,
    });
  }
  candidates.sort((left, right) => (right.voltageV - left.voltageV) || (left.pointIndex - right.pointIndex));
  return candidates.slice(0, maxPoints);
}

export type VfTargetRefusal = 'grid' | 'order' | 'cap';

export type VfTargetResult = { curve: VfCurvePoint[] } | { refusal: VfTargetRefusal };

/**
 * Clone the curve with one point's integer-MHz target. Refused when the target
 * is not an integer grid value, would leave the point above its next vertex or
 * the device maximum, below its previous vertex, or break the non-decreasing
 * order.
 */
export function buildVfTarget(
  curve: VfCurvePoint[] | null | undefined,
  pointIndex: number,
  targetFreq: number,
  range: VfCurveRange | null | undefined,
): VfTargetResult {
  if (!Array.isArray(curve) || curve.length < 2) return { refusal: 'order' };
  if (!Number.isInteger(pointIndex) || pointIndex < 0 || pointIndex >= curve.length) return { refusal: 'order' };
  if (!Number.isFinite(targetFreq) || !Number.isInteger(targetFreq) || targetFreq < 0) return { refusal: 'grid' };
  if (range && Number.isFinite(range.freqMaxMhz) && targetFreq > range.freqMaxMhz) return { refusal: 'cap' };
  if (range && Number.isFinite(range.freqMinMhz) && targetFreq < Math.ceil(range.freqMinMhz)) return { refusal: 'cap' };
  // The point is the ANCHOR for how much the WHOLE table lifts. Every point
  // gets the same delta; the top-down cap keeps the table monotone and the
  // top plateau tied.
  const delta = targetFreq - curve[pointIndex].freqMhz;
  if (!Number.isInteger(delta) || delta < 0) return { refusal: 'order' };
  const out = curve.map((point) => ({
    voltageV: Number(point.voltageV),
    freqMhz: Number(point.freqMhz) + delta,
  }));
  const max = Math.min(
    range && Number.isFinite(range.freqMaxMhz) ? Number(range.freqMaxMhz) : Number.POSITIVE_INFINITY,
    VF_SCAN_TARGET_MHZ,
  );
  for (let index = out.length - 1; index >= 0; index -= 1) {
    const cap = index === out.length - 1 ? max : out[index + 1].freqMhz;
    out[index].freqMhz = Math.min(out[index].freqMhz, cap);
  }
  for (let index = out.length - 2; index >= 0; index -= 1) {
    if (curve[index].freqMhz === curve[index + 1].freqMhz) out[index].freqMhz = out[index + 1].freqMhz;
  }
  for (let index = 0; index < out.length; index += 1) {
    if (out[index].freqMhz < curve[index].freqMhz) return { refusal: 'cap' };
    if (index > 0 && out[index].freqMhz < out[index - 1].freqMhz) return { refusal: 'order' };
  }
  return { curve: out };
}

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
  const write: Settings = liveCurve
    ? { vfCurve: target, vfCurveBaseline: liveCurve }
    : { vfCurve: target };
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
  const stockTop = Math.max(...stock.map((point) => Number(point.freqMhz)));
  const liveTop = Math.max(...live.map((point) => Number(point.freqMhz)));
  return {
    code: 'vf-curve-custom',
    message: 'Core Offset needs the stock VF curve — the current curve is custom (top '
      + liveTop + ' MHz vs stock ' + stockTop + ' MHz). Reset the VF curve to stock first.',
  };
}

/**
 * True when the live curve is the restore target up to the documented
 * 150 mV COMMON voltage origin shift; frequencies must match exactly.
 */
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

export interface VfScanBudgetInput {
  steps?: number;
  writes?: number;
  elapsedSec?: number;
}

export interface VfScanBudgetOptions {
  maxSteps?: number;
  maxWrites?: number;
  maxSeconds?: number;
}

/** Step/write/time caps for the single continuous scan session. */
export function vfScanBudget(
  input: VfScanBudgetInput,
  options: VfScanBudgetOptions = {},
): { allowed: boolean; reason: string | null; remainingSec: number } {
  const maxSeconds = Number.isFinite(options.maxSeconds) ? Math.max(0, Number(options.maxSeconds)) : VF_SCAN_BUDGET_SEC;
  const maxSteps = Number.isFinite(options.maxSteps) ? Math.max(0, Number(options.maxSteps)) : VF_SCAN_MAX_STEPS;
  const maxWrites = Number.isFinite(options.maxWrites) ? Math.max(0, Number(options.maxWrites)) : VF_SCAN_MAX_WRITES;
  const elapsedSec = Number.isFinite(input.elapsedSec) ? Math.max(0, Number(input.elapsedSec)) : 0;
  const remainingSec = Math.max(0, maxSeconds - elapsedSec);
  if (elapsedSec >= maxSeconds) {
    return { allowed: false, reason: 'The scan time budget (' + maxSeconds + ' s) is exhausted.', remainingSec: 0 };
  }
  if (Number(input.steps ?? 0) >= maxSteps) {
    return { allowed: false, reason: 'The scan step budget (' + maxSteps + ') is exhausted.', remainingSec };
  }
  if (Number(input.writes ?? 0) >= maxWrites) {
    return { allowed: false, reason: 'The scan write budget (' + maxWrites + ') is exhausted.', remainingSec };
  }
  return { allowed: true, reason: null, remainingSec };
}
