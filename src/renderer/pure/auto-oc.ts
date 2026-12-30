import { controlDisplay } from './slider.ts';
import type { RangeInfo, VfCurveRange } from '../types.ts';
import { coreOffsetCurveRefusal, evaluateVfCurveTables, vfCurveRangeValid } from './vf-scan.ts';
import type { VfCurvePoint } from './vf-curve.ts';
import type { ArcPowerApi } from '../arcpower.d.ts';

// Auto Tuning staged planning and soak classification (pure, DOM-free).
//
// Three stages, one control each, in this order:
//   1. pl       - the device maximum (the user's safe power envelope), one step
//   2. voltage  - +30 mV when the range allows positive offsets (one step);
//                 a negative-only range keeps the bounded -10 mV sweep
//   3. core     - raise gpuFreqOffsetMhz in +25 MHz steps up to 175 MHz
//   4. vram     - raise the VRAM clock in 25 MHz steps to min(2500, range.max),
//                 settle 3 s then run an 8 s window, last on the same continuous
//                 Stability session
//
// Values in a stage plan are DISPLAY units (W, V, MHz). The modal converts a
// step to the raw apply value with the same controlDisplay() mapping the
// Tuning page uses. The live sweep stays behind the native gate.
//
// Test durations are per stage: the power-limit and voltage steps settle
// quickly (5 s each, two separate windows), while core runs a 20 s window per
// step followed by a 60 s final stability test at the last passing step.

export const AUTO_OC_CAP_MHZ = 175;
export const AUTO_OC_STEP_MHZ = 25;
/** Each short stage gets its own 5 s window (PL and voltage are 10 s total). */
export const AUTO_OC_PL_SOAK_SEC = 5;
export const AUTO_OC_VOLT_SOAK_SEC = 5;
/** Legacy 5 s fallback used when a stage plan omits its own soak. */
export const AUTO_OC_PL_VOLT_SOAK_SEC = 5;
/** Core step window. */
export const AUTO_OC_CORE_SOAK_SEC = 20;
/** Final validation at the last passing core step. */
export const AUTO_OC_FINAL_VALIDATION_SEC = 60;
/**
 * The Stability workload cadence every Auto Tuning window asks for (the shared
 * stability default). One constant so the opt-in supervised test on the Tuning
 * page cannot drift from the final stability test's own cadence.
 */
export const AUTO_OC_CADENCE_MS = 600;
/** Bounded step-down retests after a failed final stability test. */
export const AUTO_OC_FINAL_VALIDATION_STEP_DOWNS = 2;
/** Default/global window kept for plan-level compatibility. */
export const AUTO_OC_SOAK_SEC = AUTO_OC_CORE_SOAK_SEC;
export const AUTO_OC_ABORT_TEMP_C = 85;
/** The user-approved positive voltage target (+30 mV), capped by the range. */
export const AUTO_OC_VOLT_POSITIVE_V = 0.03;
export const AUTO_OC_VOLT_STEP_V = 0.01;
export const AUTO_OC_VOLT_FLOOR_V = -0.2;
/** VRAM target/step in display MHz. The device range/units are read at runtime. */
export const AUTO_OC_VRAM_TARGET_MHZ = 2500;
export const AUTO_OC_VRAM_STEP_MHZ = 25;
/**
 * The mock preview clock advance per now() call.
 *
 * The runner's stale-feed watchdog allows a running window 5 s of clock with
 * no new sample, and it reads now() twice per poll iteration. A 5 s step
 * therefore read as a 10 s gap and killed the first continuous core window as
 * workload-hung (no result, no fly-in). 1 s keeps every iteration well under
 * the watchdog while the whole preview still finishes in seconds.
 */
export const AUTO_OC_PREVIEW_CLOCK_STEP_MS = 1000;
export const AUTO_OC_VRAM_SOAK_SEC = 8;
export const AUTO_OC_VRAM_SETTLE_SEC = 3;
/** Measured per-step overhead allowance: apply, read-back, settle and window. */
export const AUTO_OC_VRAM_STEP_OVERHEAD_SEC = 20;
/** The combined 60 s validation's step-back/revert and polling margin. */
export const AUTO_OC_VALIDATION_MARGIN_SEC = 30;
/** The validation-row budget: first + up to three isolation steps + confirmation. */
export const AUTO_OC_VALIDATION_ATTEMPTS_MAX = 5;
export const AUTO_OC_SESSION_CLAMP_SEC = 900;

/** The session budget for one validation attempt: 60 s + margin. */
export function vramValidationSessionSeconds(): number {
  return AUTO_OC_FINAL_VALIDATION_SEC + AUTO_OC_VALIDATION_MARGIN_SEC;
}

/**
 * The VRAM session budget: every 8 s step, its 3 s settle, a 20 s per-step
 * overhead allowance, and one validation attempt budget per isolation row.
 * The attempt count is reduced up front when the whole plan cannot fit 900 s.
 */
export function vramSessionSeconds(stepCount: number, validationAttempts = 1): number {
  const steps = Math.max(0, Math.floor(Number(stepCount) || 0));
  const attempts = Math.max(1, Math.min(AUTO_OC_VALIDATION_ATTEMPTS_MAX, Math.floor(Number(validationAttempts) || 1)));
  const seconds = steps * (AUTO_OC_VRAM_SETTLE_SEC + AUTO_OC_VRAM_SOAK_SEC + AUTO_OC_VRAM_STEP_OVERHEAD_SEC)
    + attempts * vramValidationSessionSeconds();
  return Math.min(AUTO_OC_SESSION_CLAMP_SEC, seconds);
}

/** The attempt budget that still fits the 900 s session clamp. */
export function vramValidationAttempts(stepCount: number): number {
  const steps = Math.max(0, Math.floor(Number(stepCount) || 0));
  const perStep = AUTO_OC_VRAM_SETTLE_SEC + AUTO_OC_VRAM_SOAK_SEC + AUTO_OC_VRAM_STEP_OVERHEAD_SEC;
  const available = AUTO_OC_SESSION_CLAMP_SEC - steps * perStep;
  return Math.max(1, Math.min(AUTO_OC_VALIDATION_ATTEMPTS_MAX,
    Math.floor(available / vramValidationSessionSeconds())));
}

export interface AutoOcRange { min: number; max: number; step?: number | null }

export type AutoOcStageName = 'pl' | 'voltage' | 'core' | 'vram';
export type AutoOcStageUnits = 'W' | 'V' | 'MHz';
export type AutoOcSkipReason =
  | 'unsupported'
  | 'no-range'
  | 'no-negative-range'
  | 'at-ceiling'
  | 'unknown-current'
  | 'excluded'
  | 'degenerate';

export interface AutoOcPlan {
  stepsMhz: number[];
  stepMhz: number;
  capMhz: number;
  soakSeconds: number;
  abortTemperatureC: number;
}

/** Core-offset step plan (kept for the planner's own core stage). */
export function planAutoOc(
  range: AutoOcRange | null | undefined,
  options: { capMhz?: number; stepMhz?: number; soakSeconds?: number } = {},
): AutoOcPlan {
  const capLimit = options.capMhz ?? AUTO_OC_CAP_MHZ;
  const requestedStep = Math.max(1, Math.abs(Number(options.stepMhz ?? AUTO_OC_STEP_MHZ)));
  const deviceStep = Math.max(1, Math.abs(Number(range?.step ?? 1) || 1));
  const stepMhz = Math.max(requestedStep, deviceStep);
  const max = Number.isFinite(range?.max) ? Math.floor(Number(range?.max)) : 0;
  const capMhz = Math.max(0, Math.min(capLimit, max));
  const gridMin = Number.isFinite(range?.min) ? Number(range?.min) : 0;
  const stepsMhz: number[] = [];
  for (let value = stepMhz; value <= capMhz + 1e-9; value += stepMhz) {
    const snapped = round(snapToDeviceGrid(value, gridMin, deviceStep), 3);
    if (snapped > 0 && snapped <= capMhz + 1e-9) stepsMhz.push(snapped);
  }
  return {
    stepsMhz: dedupeSorted(stepsMhz), stepMhz, capMhz,
    soakSeconds: options.soakSeconds ?? AUTO_OC_SOAK_SEC,
    abortTemperatureC: AUTO_OC_ABORT_TEMP_C,
  };
}

export interface AutoOcStageInput {
  /** The capability exposes this control (controls[key] === true). */
  supported: boolean;
  /** The live value in display units (null/absent when unknown). */
  current: number | null;
  /** The capability range in display units (null when absent). */
  range: AutoOcRange | null;
}

export interface AutoOcStagePlan {
  stage: AutoOcStageName;
  label: string;
  units: AutoOcStageUnits;
  /** The control key this stage writes. */
  control: 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts';
  supported: boolean;
  skipReason: AutoOcSkipReason | null;
  current: number | null;
  /** Display-unit target values, applied in order. */
  steps: number[];
  stepSize: number;
  /** Highest value the stage may reach (display units). */
  limit: number | null;
  /** Human copy explaining why the stage will not run (null when it runs). */
  skipDetail: string | null;
  /** Requested VRAM rungs excluded because the native setter would move them. */
  unusableRungs?: { requested: number; mapped: number; native: number; reason: string }[];
  /** Non-blocking explanation of excluded rungs; shown even when the stage runs. */
  note?: string | null;
  /** Stability soak window for every step of THIS stage. */
  soakSeconds: number;
}

export interface AutoOcStagedPlan {
  stages: AutoOcStagePlan[];
  soakSeconds: number;
  abortTemperatureC: number;
}

export interface AutoOcPlanOptions {
  soakSeconds?: number;
  voltPositiveV?: number;
  voltStepV?: number;
  voltFloorV?: number;
  capMhz?: number;
  stepMhz?: number;
  vramTargetMhz?: number;
  vramStepMhz?: number;
  /** False excludes the VRAM stage by user choice: no steps, no writes. */
  includeVram?: boolean;
}

function round(value: number, decimals: number): number {
  const factor = 10 ** decimals;
  return Math.round(value * factor) / factor;
}

/**
 * Snap a candidate to the device's permitted grid: min + round((v-min)/step)*step.
 * The driver only accepts grid points, so the planned/shown value must already
 * be the value the setter can verify. Falls back to the raw candidate when the
 * grid is unusable.
 */
export function snapToDeviceGrid(value: number, min: number, step: number): number {
  if (!Number.isFinite(value)) return value;
  if (!Number.isFinite(step) || step <= 0 || !Number.isFinite(min)) return value;
  return min + Math.round((value - min) / step) * step;
}

function dedupeSorted(values: number[]): number[] {
  const seen = new Set<number>();
  const out: number[] = [];
  for (const value of values) {
    const key = Number(value.toPrecision(12));
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(key);
  }
  return out;
}

/** Stage/direction-aware copy for a skipped stage. */
export function autoOcSkipDetail(
  stage: AutoOcStageName,
  reason: AutoOcSkipReason,
  details: { targetMv?: number; capMhz?: number; vramTargetMhz?: number } = {},
): string {
  if (reason === 'excluded') return 'VRAM overclock excluded - the current VRAM clock is kept unchanged.';
  if (reason === 'unsupported' || reason === 'no-range') return 'Not exposed by this GPU - the current value is kept.';
  if (reason === 'degenerate') return 'The device range is degenerate - the current value is kept.';
  if (reason === 'no-negative-range') return 'No negative voltage range - the current value is kept.';
  if (reason === 'unknown-current') return 'The live value is unknown - the stage is skipped.';
  if (stage === 'pl') return 'Already at the maximum power limit.';
  if (stage === 'core') return 'Already at the +' + (details.capMhz ?? AUTO_OC_CAP_MHZ) + ' MHz core target.';
  if (stage === 'vram') return 'Already at the ' + (details.vramTargetMhz ?? AUTO_OC_VRAM_TARGET_MHZ) + ' MHz VRAM target.';
  if (typeof details.targetMv === 'number' && details.targetMv > 0) {
    return 'Already at the +' + details.targetMv + ' mV voltage target.';
  }
  return 'Already at the voltage floor.';
}

/** The step window for a stage (PL/voltage 5 s, core 20 s, VRAM 8 s). */
export function autoOcStageSoakSeconds(stage: AutoOcStageName): number {
  if (stage === 'pl') return AUTO_OC_PL_SOAK_SEC;
  if (stage === 'voltage') return AUTO_OC_VOLT_SOAK_SEC;
  if (stage === 'vram') return AUTO_OC_VRAM_SOAK_SEC;
  return AUTO_OC_CORE_SOAK_SEC;
}

function skipped(
  stage: AutoOcStageName,
  label: string,
  units: AutoOcStageUnits,
  control: AutoOcStagePlan['control'],
  reason: AutoOcSkipReason,
  current: number | null,
  stepSize: number,
  details: { targetMv?: number; capMhz?: number; vramTargetMhz?: number } = {},
): AutoOcStagePlan {
  return {
    stage, label, units, control,
    supported: reason !== 'unsupported' && reason !== 'no-range' && reason !== 'excluded',
    skipReason: reason,
    current,
    steps: [],
    stepSize,
    limit: null,
    skipDetail: autoOcSkipDetail(stage, reason, details),
    soakSeconds: autoOcStageSoakSeconds(stage),
  };
}

/**
 * The honest power-limit target: the driver-accepted maximum.
 *
 * The documented device-limits row may claim a higher KMD ceiling (A770
 * 375 W) than the driver actually accepts (a live card reported a 247.4 W
 * clamp). A plan must never request what the driver rejects, so the target
 * is the LOWER of the documented ceiling and the driver's own range max.
 * A requested/effective pair is only reported when an apply itself clamps.
 */
export function autoOcPowerLimitTarget(
  documentedMaxW: number | null | undefined,
  driverMaxW: number | null | undefined,
): number | null {
  const documented = typeof documentedMaxW === 'number' && Number.isFinite(documentedMaxW) ? documentedMaxW : null;
  const driver = typeof driverMaxW === 'number' && Number.isFinite(driverMaxW) ? driverMaxW : null;
  if (documented === null) return driver;
  if (driver === null) return documented;
  return Math.min(documented, driver);
}

/**
 * PL stage: ONE target, the device maximum. The product treats the card's
 * published maximum power limit as the user's safe envelope, so a staged
 * +10 W ladder no longer applies.
 */
export function planPowerLimitStage(input: AutoOcStageInput, _options: AutoOcPlanOptions = {}): AutoOcStagePlan {
  const current = Number.isFinite(input.current) ? Number(input.current) : null;
  if (!input.supported || !input.range) return skipped('pl', 'Power limit', 'W', 'powerLimitW', 'unsupported', current, 0);
  if (current === null) return skipped('pl', 'Power limit', 'W', 'powerLimitW', 'unknown-current', null, 0);
  const max = Number(input.range.max);
  if (!Number.isFinite(max) || max <= 0) return skipped('pl', 'Power limit', 'W', 'powerLimitW', 'no-range', current, 0);
  const min = Number.isFinite(Number(input.range.min)) ? Number(input.range.min) : 0;
  const grid = Math.abs(Number(input.range.step ?? 0)) > 0 ? Math.abs(Number(input.range.step)) : 1;
  let target = snapToDeviceGrid(max, min, grid);
  if (target > max + 1e-9) target -= grid; // never plan above the device maximum
  target = round(target, 2);
  if (target <= current + 1e-9) return skipped('pl', 'Power limit', 'W', 'powerLimitW', 'at-ceiling', current, 0);
  return {
    stage: 'pl', label: 'Power limit', units: 'W', control: 'powerLimitW',
    supported: true, skipReason: null, current,
    steps: [target], stepSize: round(target - current, 2), limit: target,
    skipDetail: null,
    soakSeconds: autoOcStageSoakSeconds('pl'),
  };
}

/**
 * Voltage stage: positive offsets are part of Auto Tuning.
 * - A positive-capable range gets ONE target: min(+30 mV, range.max).
 * - A negative-only range keeps the previous bounded -10 mV sweep to
 *   max(range.min, -0.2 V).
 */
export function planVoltageStage(input: AutoOcStageInput, options: AutoOcPlanOptions = {}): AutoOcStagePlan {
  const stepV = Math.max(0.001, Number(options.voltStepV ?? AUTO_OC_VOLT_STEP_V));
  const floorV = Math.min(-stepV, Number(options.voltFloorV ?? AUTO_OC_VOLT_FLOOR_V));
  const positiveCap = Math.max(0, Number(options.voltPositiveV ?? AUTO_OC_VOLT_POSITIVE_V));
  const current = Number.isFinite(input.current) ? Number(input.current) : null;
  if (!input.supported || !input.range) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'unsupported', current, stepV);
  const min = Number(input.range.min);
  const max = Number(input.range.max);
  if (!Number.isFinite(min) || !Number.isFinite(max)) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'no-range', current, stepV);
  // Like PL: an unknown live value must not be planned as 0 V (it would write
  // an offset the user never had, and the restore baseline could not cover it).
  if (current === null) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'unknown-current', null, stepV);
  const start = current;
  const grid = Math.abs(Number(input.range.step ?? 0)) > 0 ? Math.abs(Number(input.range.step)) : stepV;

  if (max > 0) {
    // Positive target (the user's +30 mV envelope), capped by the range.
    const rawTarget = Math.min(positiveCap, max);
    let target = snapToDeviceGrid(rawTarget, min, grid);
    if (target > rawTarget + 1e-9) target -= grid;
    target = round(target, 3);
    if (target <= 0 || target <= start + 1e-9) {
      // Report the actual positive target (e.g. +30 mV), never the negative copy.
      return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'at-ceiling', start, stepV,
        { targetMv: Math.round(rawTarget * 1000) });
    }
    return {
      stage: 'voltage', label: 'Voltage offset', units: 'V', control: 'gpuVoltOffsetV',
      supported: true, skipReason: null, current: start,
      steps: [target], stepSize: round(target - start, 3), limit: target,
      skipDetail: null,
      soakSeconds: autoOcStageSoakSeconds('voltage'),
    };
  }

  if (min >= 0) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'no-negative-range', current, stepV);
  const rawFloor = Math.max(min, floorV);
  if (start - stepV < rawFloor - 1e-9) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'at-ceiling', start, stepV);
  const steps: number[] = [];
  // Integer millivolts keep the -0.01 V increments free of binary-float drift;
  // the result is then snapped to the device's own voltage grid, which also
  // keeps the floor on a grid point (never below the user's floor).
  const floorMv = Math.round(rawFloor * 1000);
  for (let mv = Math.round(start * 1000) - Math.round(stepV * 1000); mv >= floorMv; mv -= Math.round(stepV * 1000)) {
    let snapped = snapToDeviceGrid(mv / 1000, min, grid);
    if (snapped < rawFloor - 1e-9) snapped += grid;
    snapped = round(snapped, 3);
    if (snapped < start - 1e-9 && snapped >= rawFloor - 1e-9) steps.push(snapped);
  }
  const limit = steps.length > 0 ? steps[steps.length - 1] : round(rawFloor, 3);
  if (steps.length === 0) return skipped('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV', 'at-ceiling', start, stepV);
  return {
    stage: 'voltage', label: 'Voltage offset', units: 'V', control: 'gpuVoltOffsetV',
    supported: true, skipReason: null, current: start,
    steps: dedupeSorted(steps), stepSize: stepV, limit,
    skipDetail: null,
    soakSeconds: autoOcStageSoakSeconds('voltage'),
  };
}

/** Core stage: +25 MHz per step from stock up to min(175 MHz, range max). */
export function planCoreStage(range: AutoOcRange | null | undefined, options: AutoOcPlanOptions = {}): AutoOcStagePlan {
  const plan = planAutoOc(range, options);
  const current = 0;
  if (!range || !Number.isFinite(Number(range.max)) || Number(range.max) <= 0) {
    return skipped('core', 'Core offset', 'MHz', 'gpuFreqOffsetMhz', 'no-range', current, plan.stepMhz);
  }
  if (plan.stepsMhz.length === 0) {
    return {
      ...skipped('core', 'Core offset', 'MHz', 'gpuFreqOffsetMhz', 'at-ceiling', current, plan.stepMhz, { capMhz: plan.capMhz }),
      supported: true,
    };
  }
  return {
    stage: 'core', label: 'Core offset', units: 'MHz', control: 'gpuFreqOffsetMhz',
    supported: true, skipReason: null, current,
    steps: [...plan.stepsMhz], stepSize: plan.stepMhz, limit: plan.capMhz,
    skipDetail: null,
    soakSeconds: autoOcStageSoakSeconds('core'),
  };
}

export interface AutoOcStagedInput {
  powerLimit: AutoOcStageInput;
  voltage: AutoOcStageInput;
  core: { range: AutoOcRange | null };
  /** Optional: older callers omit it and get an explicitly skipped stage. */
  vram?: AutoOcStageInput;
}

/**
 * VRAM stage: 25 MHz steps from the live value to min(2500, range.max),
 * settling 3 s and running an 8 s window per step.
 * The range/current are DISPLAY MHz after the capability unit conversion;
 * a coarser device step raises the product step. The device target is never
 * rounded up, and the live value is the first baseline (never a guessed 0).
 */
export function planVramStage(input: AutoOcStageInput, options: AutoOcPlanOptions = {}): AutoOcStagePlan {
  const targetCap = Math.min(AUTO_OC_VRAM_TARGET_MHZ, Number(options.vramTargetMhz ?? AUTO_OC_VRAM_TARGET_MHZ));
  const requestedStep = AUTO_OC_VRAM_STEP_MHZ;
  const current = Number.isFinite(input.current) ? Number(input.current) : null;
  if (options.includeVram === false) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'excluded', current, requestedStep);
  if (!input.supported || !input.range) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'unsupported', current, requestedStep);
  const min = Number(input.range.min);
  const max = Number(input.range.max);
  const deviceStep = Number(input.range.step);
  if (!Number.isFinite(min) || !Number.isFinite(max) || !Number.isFinite(deviceStep)
      || deviceStep <= 0 || max <= min || !Number.isFinite(targetCap) || targetCap <= 0) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'degenerate', current, requestedStep);
  }
  if (current === null) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'unknown-current', null, requestedStep);
  const target = Math.min(targetCap, max);
  if (target <= current + 1e-9) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'at-ceiling', current, requestedStep,
      { vramTargetMhz: target });
  }
  if (current < min - 1e-9 || current > max + 1e-9) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'degenerate', current, requestedStep);
  }
  const steps: number[] = [];
  const unusableRungs: NonNullable<AutoOcStagePlan['unusableRungs']> = [];
  for (const candidate of [2400, 2425, 2450, 2460, 2470, 2480, 2490, 2500]) {
    const ceiling = Math.min(candidate, target);
    if (ceiling < min) continue;
    const snapped = Number((min + Math.floor((ceiling - min) / deviceStep + 1e-9) * deviceStep).toPrecision(12));
    if (snapped <= current + 1e-9) continue;
    const native = Math.min(max, Math.max(min, Math.round(snapped / deviceStep) * deviceStep));
    if (Math.abs(native - snapped) > Math.max(1e-9, deviceStep * 1e-8)) {
      unusableRungs.push({ requested: candidate, mapped: snapped, native, reason: 'Native snap changes the device-grid target.' });
      continue;
    }
    steps.push(snapped);
  }
  const unique = dedupeSorted(steps);
  const note = unusableRungs.length
    ? unusableRungs.length + ' requested VRAM rung(s) skipped. A native snap changes the device-grid target: requested '
      + unusableRungs[0].requested + ' MHz maps to ' + unusableRungs[0].mapped + ' MHz, but the setter would emit '
      + unusableRungs[0].native + ' MHz.'
    : null;
  if (unique.length === 0) {
    const result = skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'at-ceiling', current, requestedStep,
      { vramTargetMhz: target });
    if (note) result.skipDetail = note;
    result.unusableRungs = unusableRungs;
    result.note = note;
    return result;
  }
  return {
    stage: 'vram', label: 'VRAM clock', units: 'MHz', control: 'vramFreqOffsetGts',
    supported: true, skipReason: null, current,
    steps: unique, stepSize: requestedStep, limit: target,
    unusableRungs, note,
    skipDetail: null,
    soakSeconds: autoOcStageSoakSeconds('vram'),
  };
}

/** The ordered PL -> voltage -> core -> VRAM plan. */
export function planAutoOcStages(input: AutoOcStagedInput, options: AutoOcPlanOptions = {}): AutoOcStagedPlan {
  return {
    stages: [
      planPowerLimitStage(input.powerLimit, options),
      planVoltageStage(input.voltage, options),
      planCoreStage(input.core.range, options),
      planVramStage(input.vram ?? { supported: false, current: null, range: null }, options),
    ],
    soakSeconds: options.soakSeconds ?? AUTO_OC_SOAK_SEC,
    abortTemperatureC: AUTO_OC_ABORT_TEMP_C,
  };
}

// ---------------------------------------------------------------------------
// Capability/state -> stage plan (the modal's conversion, pure and testable)
// ---------------------------------------------------------------------------

/** The renderer capability payload subset the planner needs. */
export interface AutoOcCapsLike {
  controls?: Record<string, boolean> | null;
  ranges?: Record<string, RangeInfo> | null;
  deviceName?: string | null;
}

/** The raw live values (`DeviceState` in the raw control unit). */
export interface AutoOcStateLike {
  powerLimitW?: number | null;
  gpuVoltOffsetV?: number | null;
  gpuFreqOffsetMhz?: number | null;
  vramFreqOffsetGts?: number | null;
}

export type AutoOcControlKey = 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts';

export interface AutoOcUnitConversion {
  toDisplay(raw: number): number;
  toRaw(display: number): number;
}

const IDENTITY_UNITS: AutoOcUnitConversion = { toDisplay: (value) => value, toRaw: (value) => value };

export function autoOcControlKey(stage: AutoOcStageName): AutoOcControlKey {
  if (stage === 'pl') return 'powerLimitW';
  if (stage === 'voltage') return 'gpuVoltOffsetV';
  if (stage === 'vram') return 'vramFreqOffsetGts';
  return 'gpuFreqOffsetMhz';
}

/** controls[key] === true AND a capability range exists. */
export function autoOcStageSupported(caps: AutoOcCapsLike | null | undefined, stage: AutoOcStageName): boolean {
  const key = autoOcControlKey(stage);
  if (!caps?.ranges?.[key]) return false;
  const control = stage === 'pl' ? 'powerLimit'
    : stage === 'voltage' ? 'gpuVoltOffset'
      : stage === 'vram' ? 'vramFreqOffset'
        : 'gpuFreqOffset';
  return caps.controls?.[control] === true || (stage === 'vram' && caps.controls?.vramFreqOffsetGts === true);
}

/**
 * Raw <-> display conversion for one stage:
 * - PL: a percent-shaped Battlemage enum converts to watts via the board class;
 * - voltage: a percent-shaped enum is millivolts (1:1) and the plan speaks
 *   volts, so a factor of 1000 applies;
 * - core: MHz on both sides.
 */
export function autoOcStageUnits(
  stage: AutoOcStageName,
  caps: AutoOcCapsLike | null | undefined,
  deviceName = '',
): AutoOcUnitConversion {
  const key = autoOcControlKey(stage);
  const range = caps?.ranges?.[key];
  if (!range || stage === 'core') return IDENTITY_UNITS;
  if (stage === 'vram') {
    // The contract key says GTS, but Battlemage reports whole MHz. Read the
    // capability units at runtime; only a GTS-shaped range converts x1000.
    const units = String(range.units ?? '');
    const gts = /^(gts|gt\/s|gtps)$/i.test(units);
    return gts
      ? { toDisplay: (value) => value * 1000, toRaw: (value) => value / 1000 }
      : IDENTITY_UNITS;
  }
  const display = controlDisplay(key, range, deviceName || caps?.deviceName || '');
  if (stage === 'voltage' && display.units === 'mV') {
    return {
      toDisplay: (raw) => display.toDisplay(raw) / 1000,
      toRaw: (volts) => display.fromDisplay(volts * 1000),
    };
  }
  return { toDisplay: (raw) => display.toDisplay(raw), toRaw: (value) => display.fromDisplay(value) };
}

/** One stage value in display units: W for power limit, signed V (3dp) for
 *  voltage, MHz (signed for core) otherwise. Shared by the runner's status
 *  copy and the modal's step rows - one formatting, no drift. */
export function formatStageValue(stage: AutoOcStageName, value: number): string {
  if (stage === 'pl') return value + ' W';
  if (stage === 'voltage') return (value > 0 ? '+' : '') + value.toFixed(3) + ' V';
  if (stage === 'vram') return value + ' MHz';
  return (value > 0 ? '+' : '') + value + ' MHz';
}

/** The capability range in display units (null when absent/invalid). */
export function autoOcStageRange(
  stage: AutoOcStageName,
  caps: AutoOcCapsLike | null | undefined,
  deviceName = '',
): { min: number; max: number; step: number } | null {
  const range = caps?.ranges?.[autoOcControlKey(stage)];
  if (!range || !Number.isFinite(range.min) || !Number.isFinite(range.max)) return null;
  if (stage === 'vram' && (!/^(mhz|gts|gt\/s|gtps)$/i.test(String(range.units ?? ''))
    || !Number.isFinite(range.step) || Number(range.step) <= 0 || range.max <= range.min)) return null;
  const units = autoOcStageUnits(stage, caps, deviceName);
  const step = stage === 'core'
    ? Math.abs(Number.isFinite(range.step) && range.step > 0 ? range.step : 1)
    : Math.abs(units.toDisplay(range.min + (Number.isFinite(range.step) && range.step > 0 ? range.step : 1)) - units.toDisplay(range.min));
  return {
    min: units.toDisplay(range.min),
    max: units.toDisplay(range.max),
    step: Number.isFinite(step) && step > 0 ? step : 1,
  };
}

/** The ordered staged plan for a capability payload + raw device state. */
export function buildAutoOcStagedPlan(
  caps: AutoOcCapsLike | null | undefined,
  state: AutoOcStateLike | null | undefined,
  deviceName = '',
  options: AutoOcPlanOptions = {},
): AutoOcStagedPlan {
  const name = deviceName || caps?.deviceName || '';
  const units = {
    pl: autoOcStageUnits('pl', caps, name),
    voltage: autoOcStageUnits('voltage', caps, name),
    core: IDENTITY_UNITS,
    vram: autoOcStageUnits('vram', caps, name),
  };
  const live = (value: number | null | undefined): number | null =>
    (typeof value === 'number' && Number.isFinite(value) ? value : null);
  const plRaw = live(state?.powerLimitW);
  const voltRaw = live(state?.gpuVoltOffsetV);
  const vramRaw = live(state?.vramFreqOffsetGts);
  return planAutoOcStages({
    powerLimit: {
      supported: autoOcStageSupported(caps, 'pl'),
      current: plRaw === null ? null : units.pl.toDisplay(plRaw),
      range: autoOcStageRange('pl', caps, name),
    },
    voltage: {
      supported: autoOcStageSupported(caps, 'voltage'),
      current: voltRaw === null ? null : units.voltage.toDisplay(voltRaw),
      range: autoOcStageRange('voltage', caps, name),
    },
    core: { range: autoOcStageRange('core', caps, name) },
    vram: {
      supported: autoOcStageSupported(caps, 'vram'),
      current: vramRaw === null ? null : units.vram.toDisplay(vramRaw),
      range: autoOcStageRange('vram', caps, name),
    },
  }, options);
}

/** A device/offset-scoped, id-safe Auto Tuning profile id. */
export function autoOcProfileId(deviceKey: string | null | undefined, mhz: number, fallback = 'gpu'): string {
  const raw = typeof deviceKey === 'string' && deviceKey.trim().length > 0 ? deviceKey.trim() : fallback;
  const safe = raw.replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 96) || fallback;
  const offset = Math.round(Number.isFinite(mhz) ? mhz : 0);
  return 'auto-tuning-' + safe + '-' + (offset >= 0 ? String(offset) : 'n' + Math.abs(offset)) + 'mhz';
}

export interface AutoOcFacts {
  battlemage: boolean;
  /** The resolved adapter model. Auto Tuning is offered on Intel Arc B570 and
   *  B580 only; `null` is a blocking refusal. Undefined keeps older callers on
   *  the B-series gate alone. */
  autoTuningModel?: 'B570' | 'B580' | null;
  integrated: boolean;
  mobile: boolean;
  offsetSupported: boolean;
  offsetRange: AutoOcRange | null;
  liveOffsetMhz: number | null;
  fanControl: boolean;
  fanMode: string | null;
  activeProfile: boolean;
  arcSleepActive: boolean;
  /** Arc Sleep reported its controller `error` status: use its own refusal. */
  arcSleepError?: boolean;
  stabilityRunning: boolean;
  /** Optional capability rows for the preflight checklist. */
  powerLimitSupported?: boolean;
  voltageSupported?: boolean;
}

export interface AutoOcRefusal { code: string; message: string }

/** Persisted Arc Sleep policy toggles plus the runtime recovery journal. */
export interface AutoOcArcSleepSettingsLike {
  arcSleep?: {
    idleEnabled?: unknown;
    adaptiveEnabled?: unknown;
  } | null;
  /** Present in the profiles-list settings envelope at runtime. */
  arcSleepJournal?: unknown;
}

/** The live Arc Sleep snapshot fields Auto Tuning admission needs. */
export interface AutoOcArcSleepSnapshotLike {
  policy?: 'idle' | 'adaptive' | null;
  status?: string | null;
}

export interface AutoOcArcSleepGate {
  /**
   * Some Arc Sleep policy is enabled (even while temporarily released), the
   * controller is recovering or holding the cap, or a persisted Arc Sleep
   * journal is present.
   */
  active: boolean;
  /** The live snapshot reports the controller's `error` status. */
  error: boolean;
}

/**
 * The ONE Arc Sleep admission gate for Auto Tuning.
 *
 * Auto Tuning is blocked while ANY Arc Sleep policy is enabled (Idle or
 * Adaptive, even if the controller has temporarily released the cap), while
 * recovery/external-change owns the limiter, or while a persisted Arc Sleep
 * journal is present. The snapshot's `error` status is returned separately so
 * admission can refuse clearly instead of treating it as a missing preflight
 * read. Persisted policy toggles are checked as well as the live `policy`
 * field: the live field is null whenever a policy is between triggers.
 */
export function autoOcArcSleepGate(input: {
  snapshot?: AutoOcArcSleepSnapshotLike | null;
  settings?: AutoOcArcSleepSettingsLike | null;
} = {}): AutoOcArcSleepGate {
  const snapshot = input.snapshot ?? null;
  const arcSleep = input.settings?.arcSleep ?? null;
  const journal = input.settings?.arcSleepJournal;
  const policyEnabled = arcSleep?.idleEnabled === true
    || arcSleep?.adaptiveEnabled === true
    || snapshot?.policy === 'idle'
    || snapshot?.policy === 'adaptive'
    || snapshot?.status === 'idle'
    || snapshot?.status === 'adaptive';
  const journalPresent = journal !== undefined && journal !== null;
  const recovering = snapshot?.status === 'recovery-pending' || snapshot?.status === 'external-change';
  return {
    active: policyEnabled || journalPresent || recovering,
    error: snapshot?.status === 'error',
  };
}

/** Clear refusal copy when Arc Sleep reports its controller `error` status. */
export const AUTO_OC_ARC_SLEEP_ERROR_MESSAGE =
  'Arc Sleep reported an error. Resolve it on the Arc Sleep page before running Auto Tuning.';

/** Read the complete post-consent inputs without using cached fallbacks. */
export async function readAutoOcFreshInputs(api: Pick<ArcPowerApi,
  'getCurrentSettings' | 'getCapabilities' | 'autoOcGate' | 'profilesList'
  | 'arcSleepStateGet' | 'stabilityRunStatus' | 'health' | 'autoOcJournalGet'>, deviceId: number) {
  const [state, caps, gate, profiles, arcSleep, stability, health, journal] = await Promise.all([
    api.getCurrentSettings(deviceId), api.getCapabilities(deviceId), api.autoOcGate(), api.profilesList(),
    api.arcSleepStateGet(), api.stabilityRunStatus(), api.health(), api.autoOcJournalGet(),
  ]);
  // A null Stability status means no active run, and a null journal means no
  // pending record. Other missing payloads are not evidence of a safe state.
  if (!state || !caps || !gate || !profiles || !arcSleep || !health
    || stability === undefined || journal === undefined) {
    throw new Error('Required Auto Tuning preflight data is unavailable.');
  }
  if (!['disabled', 'ready', 'idle', 'adaptive', 'rtss-unavailable', 'limiter-unavailable',
    'igcl-static-only', 'elevation-required', 'external-change', 'recovery-pending', 'error'].includes(arcSleep.status)
    || ![null, 'idle', 'adaptive'].includes(arcSleep.policy)
    || (stability !== null && !['running', 'completed', 'aborted'].includes(stability.state))) {
    throw new Error('Required Auto Tuning preflight status is unavailable.');
  }
  return { state, caps, gate, profiles, arcSleep, stability, health, journal };
}

/** Mirrors the native preflight; preview exempts the fan check only. */
export function autoOcPreflight(facts: AutoOcFacts, preview = false): AutoOcRefusal | null {
  if (!facts.battlemage) return { code: 'not-b-series', message: 'Auto Tuning needs an Intel Arc B-series GPU.' };
  if (facts.autoTuningModel === null) {
    return { code: 'unsupported-model', message: 'Auto Tuning needs an Intel Arc B570 or B580.' };
  }
  if (facts.integrated || facts.mobile) return { code: 'integrated-mobile', message: 'Not available on integrated, mobile or hybrid graphics.' };
  if (!autoOcCoreOffsetUsable(facts.offsetSupported, facts.offsetRange)) {
    return { code: 'no-frequency-offset', message: 'This GPU has no writable frequency offset.' };
  }
  if (facts.liveOffsetMhz !== 0) return { code: 'not-stock', message: 'Reset the GPU to stock (0 MHz) first.' };
  if (!preview && facts.fanControl && facts.fanMode !== 'auto') return { code: 'fan-not-auto', message: 'Set the fan to Auto first.' };
  if (facts.activeProfile) return { code: 'manual-profile-active', message: "Deactivate this GPU's saved profile first." };
  if (facts.arcSleepError === true) return { code: 'arc-sleep-error', message: AUTO_OC_ARC_SLEEP_ERROR_MESSAGE };
  if (facts.arcSleepActive) return { code: 'arc-sleep-active', message: 'Stop Arc Sleep first.' };
  if (facts.stabilityRunning) return { code: 'stability-active', message: 'Wait for the stability test run to finish.' };
  return null;
}

/** One shared Undervolt/Overclock preflight row. */
export type AutoOcPreflightState = 'ready' | 'not-ready' | 'unknown' | 'skipped';

export type AutoOcSharedPreflightRowId =
  | 'b-series' | 'discrete' | 'vf-curve' | 'curve-range' | 'stock-curve'
  | 'live-curve' | 'curve-reference' | 'zero-core-offsets' | 'fan-auto'
  | 'no-active-profile' | 'arc-sleep-idle' | 'stability-idle'
  | 'elevated-host' | 'live-gate';

export interface AutoOcPreflightRowBase {
  label: string;
  state: AutoOcPreflightState;
  /** Optional stage / preview exemption: a non-ready state does not block. */
  optional?: boolean;
}

export interface AutoOcPreflightRow extends AutoOcPreflightRowBase {
  id: AutoOcSharedPreflightRowId;
}

/**
 * Whether one row blocks admission. Unknown blocks (an unreadable required
 * value is never green), except on an optional stage; skipped never blocks.
 */
export function autoOcRowBlocks(row: AutoOcPreflightRowBase): boolean {
  return row.state === 'not-ready' || (row.state === 'unknown' && !row.optional);
}

export interface AutoOcSharedPreflightInput {
  battlemage: boolean;
  /** Resolved B570/B580 model; null is a blocking refusal. */
  autoTuningModel?: 'B570' | 'B580' | null;
  integrated: boolean;
  mobile: boolean;
  /** The capabilities read succeeded; false makes controls UNKNOWN, never unsupported. */
  capsReadable: boolean;
  vfSupported: boolean;
  vfRange: VfCurveRange | null | undefined;
  stockCurve: VfCurvePoint[] | null | undefined;
  liveCurve: VfCurvePoint[] | null | undefined;
  freqOffsetMhz: number | null | undefined;
  voltOffsetV: number | null | undefined;
  fanControl: boolean;
  fanMode: string | null;
  activeProfile: boolean;
  arcSleepActive: boolean;
  /** Arc Sleep reported its controller `error` status: a clear refusal, never Unknown. */
  arcSleepError?: boolean;
  stabilityRunning: boolean;
  /** Native gate payload; null when the read is unavailable. */
  gate: { enabled: boolean; elevated: boolean; reason?: string | null } | null;
  /** Mock/preview host: Fan Auto, Elevated host and Live gate are exempt. */
  preview: boolean;
  /** A VF cleanup latch belongs to this GPU. */
  cleanupPending?: boolean;
}

export interface AutoOcSharedPreflight {
  rows: AutoOcPreflightRow[];
  /** First refusal in the Undervolt preflight's order and messages. */
  refusal: AutoOcRefusal | null;
}

/**
 * ONE evaluation of the fourteen preflight predicates shared by the
 * Undervolt and Overclock tabs. Both modes render these rows and both
 * admission decisions consume this refusal, so the checklist and the CTA can
 * never disagree. Unknown (an unreadable required value) blocks and is never
 * green; skipped is reserved for an unsupported optional stage and the
 * documented preview-only exemptions.
 */
export function evaluateAutoOcSharedPreflight(input: AutoOcSharedPreflightInput, allowRetestReferenceMismatch = false): AutoOcSharedPreflight {
  const tables = evaluateVfCurveTables(input.vfRange, input.stockCurve, input.liveCurve);
  const rangePresent = input.vfRange !== null && input.vfRange !== undefined;
  const coreZero = coreOffsetsZero(input.freqOffsetMhz, input.voltOffsetV);
  const curveState = (valid: boolean, table: VfCurvePoint[] | null | undefined): AutoOcPreflightState =>
    !input.capsReadable ? 'unknown'
      : !rangePresent ? 'unknown'
        : !tables.rangeOk ? 'not-ready'
          : table === null || table === undefined ? 'unknown'
            : valid ? 'ready' : 'not-ready';
  const referenceState: AutoOcPreflightState = !input.capsReadable || !rangePresent ? 'unknown'
    : !tables.rangeOk ? 'not-ready'
      : input.stockCurve === null || input.stockCurve === undefined
        || input.liveCurve === null || input.liveCurve === undefined ? 'unknown'
        : !tables.stockOk || !tables.liveOk ? 'not-ready'
          : tables.referenceOk ? 'ready' : 'not-ready';
  const gateState = (ok: boolean): AutoOcPreflightState =>
    input.gate === null
      ? (input.preview ? 'skipped' : 'unknown')
      : ok ? 'ready' : input.preview ? 'skipped' : 'not-ready';
  const fanState: AutoOcPreflightState = !input.fanControl || input.fanMode === 'auto'
    ? 'ready'
    : input.preview ? 'skipped'
      : input.fanMode === null ? 'unknown' : 'not-ready';
  const rows: AutoOcPreflightRow[] = [
    { id: 'b-series', label: 'B-series GPU', state: input.battlemage ? 'ready' : 'not-ready' },
    { id: 'discrete', label: 'Discrete GPU', state: !input.integrated && !input.mobile ? 'ready' : 'not-ready' },
    { id: 'vf-curve', label: 'VF curve', state: !input.capsReadable ? 'unknown' : input.vfSupported ? 'ready' : 'not-ready' },
    {
      id: 'curve-range', label: 'Curve range',
      state: !input.capsReadable ? 'unknown' : !rangePresent ? 'unknown' : tables.rangeOk ? 'ready' : 'not-ready',
    },
    { id: 'stock-curve', label: 'STOCK curve', state: curveState(tables.stockOk, input.stockCurve) },
    { id: 'live-curve', label: 'Live curve', state: curveState(tables.liveOk, input.liveCurve) },
    { id: 'curve-reference', label: 'Curve reference', state: referenceState },
    {
      id: 'zero-core-offsets', label: 'Zero core offsets',
      state: coreZero === null ? 'unknown' : coreZero ? 'ready' : 'not-ready',
    },
    { id: 'fan-auto', label: 'Fan Auto', state: fanState, optional: input.preview },
    { id: 'no-active-profile', label: 'No active profile', state: input.activeProfile ? 'not-ready' : 'ready' },
    {
      id: 'arc-sleep-idle',
      label: input.arcSleepError === true ? 'Arc Sleep error' : 'Arc Sleep idle',
      state: input.arcSleepActive || input.arcSleepError === true ? 'not-ready' : 'ready',
    },
    { id: 'stability-idle', label: 'Stability test idle', state: input.stabilityRunning ? 'not-ready' : 'ready' },
    { id: 'elevated-host', label: 'Elevated host', state: gateState(input.gate?.elevated === true), optional: input.preview },
    { id: 'live-gate', label: 'Live gate', state: gateState(input.gate?.enabled === true), optional: input.preview },
  ];

  let refusal: AutoOcRefusal | null = null;
  if (!input.battlemage) refusal = { code: 'not-b-series', message: 'VF Auto Tuning needs an Intel Arc B-series GPU.' };
  else if (input.autoTuningModel === null) refusal = { code: 'unsupported-model', message: 'Auto Tuning needs an Intel Arc B570 or B580.' };
  else if (input.integrated || input.mobile) refusal = { code: 'integrated-mobile', message: 'Not for integrated, mobile or hybrid graphics.' };
  else if (!input.vfSupported) refusal = { code: 'no-vf-curve', message: 'This GPU has no writable VF curve.' };
  else if (!tables.rangeOk) refusal = { code: 'no-vf-range', message: 'The VF curve range is unavailable.' };
  else if (input.cleanupPending === true) refusal = { code: 'vf-cleanup-pending', message: 'VF cleanup latch - Blocked: recover verified stock first' };
  else if (!tables.stockOk) refusal = { code: 'invalid-stock', message: 'Driver STOCK VF curve is not a valid table.' };
  else if (!tables.liveOk) refusal = { code: 'invalid-live', message: 'Live VF curve is not a valid table.' };
  else if (!tables.referenceOk && !allowRetestReferenceMismatch) refusal = { code: 'reference-mismatch', message: 'Live VF curve differs from STOCK. Refresh it first.' };
  else if (coreZero === null) refusal = { code: 'core-offsets-unknown', message: 'The core offsets could not be read. Refresh the GPU and try again.' };
  else if (coreZero !== true) refusal = { code: 'core-offsets', message: 'Reset both core offsets to zero first.' };
  else if (input.fanControl && input.fanMode !== 'auto' && !input.preview) refusal = { code: 'fan-not-auto', message: 'Set the fan to Auto before the VF scan.' };
  else if (input.activeProfile) refusal = { code: 'manual-profile-active', message: "Deactivate this GPU's saved profile first." };
  else if (input.arcSleepError === true) refusal = { code: 'arc-sleep-error', message: 'Arc Sleep reported an error. Resolve it on the Arc Sleep page before the VF scan.' };
  else if (input.arcSleepActive) refusal = { code: 'arc-sleep-active', message: 'Stop Arc Sleep before the VF scan.' };
  else if (input.stabilityRunning) refusal = { code: 'stability-active', message: 'Wait for the stability test to finish.' };
  else if (!input.preview && input.gate?.elevated !== true) refusal = { code: 'not-elevated', message: 'VF Auto Tuning needs an elevated Arc Power host.' };
  else if (!input.preview && input.gate?.enabled !== true) refusal = { code: 'gate', message: input.gate?.reason || 'Auto Tuning is not enabled for this host.' };
  return { rows, refusal };
}

export interface AutoOcStageRowInput {
  capsReadable: boolean;
  offsetSupported: boolean;
  offsetRange: AutoOcRange | null | undefined;
  powerLimitSupported: boolean;
  voltageSupported: boolean;
  liveOffsetMhz: number | null | undefined;
  /** An interrupted restore blocks starts until verified. */
  interruptedBlocked: boolean;
}

/**
 * The Overclock-only rows after the fourteen shared ones, in checklist order:
 * Core offset, the optional Power limit and Voltage stages, Stock core, and the
 * conditional pre-sweep restore row. The Core offset row uses the SAME
 * finite-positive-max predicate as admission.
 */
export function evaluateAutoOcStageRows(input: AutoOcStageRowInput): AutoOcPreflightRowBase[] {
  const coreOffset = autoOcCoreOffsetCapability({
    capsReadable: input.capsReadable,
    supported: input.offsetSupported,
    range: input.offsetRange,
  });
  const liveKnown = typeof input.liveOffsetMhz === 'number' && Number.isFinite(input.liveOffsetMhz);
  const rows: AutoOcPreflightRowBase[] = [
    { label: 'Core offset', state: coreOffset === null ? 'unknown' : coreOffset ? 'ready' : 'not-ready' },
    {
      label: 'Power limit',
      state: !input.capsReadable ? 'unknown' : input.powerLimitSupported ? 'ready' : 'skipped',
      optional: true,
    },
    {
      label: 'Voltage',
      state: !input.capsReadable ? 'unknown' : input.voltageSupported ? 'ready' : 'skipped',
      optional: true,
    },
    { label: 'Stock core', state: !liveKnown ? 'unknown' : input.liveOffsetMhz === 0 ? 'ready' : 'not-ready' },
  ];
  if (input.interruptedBlocked) rows.push({ label: 'Pre-sweep restore verified', state: 'not-ready' });
  return rows;
}

/**
 * The composed admission refusal: the existing core/recovery decision first,
 * then the shared preflight predicates. A VF retest deliberately runs while
 * its verified custom curve is live, so only the two curve-divergence
 * refusals are exempt for it - invalid or missing curve data and every other
 * refusal still block, and a fresh (non-retest) divergent curve blocks.
 */
export function composeAutoOcAdmissionRefusal(
  core: AutoOcRefusal | null,
  shared: AutoOcRefusal | null,
  retestVfCurve: boolean,
): AutoOcRefusal | null {
  // The caller must reevaluate all shared predicates with the reference-only
  // exception before composing. Never discard a first shared refusal here:
  // another failing predicate may follow a reference mismatch.
  if (retestVfCurve && core?.code === 'vf-curve-custom') return shared;
  return core ?? shared;
}

export interface CoreRunStartInput {
  preview: boolean;
  /** The last preflight refusal the modal knows about (null when it passed). */
  preflight: AutoOcRefusal | null;
  stockCurve: readonly VfCurvePoint[] | null | undefined;
  liveCurve: readonly VfCurvePoint[] | null | undefined;
  /** The OC mode read live immediately before the run. */
  liveMode: 'stock' | 'advanced' | null;
  previousMode: 'stock' | 'advanced' | null;
}

export interface CoreRunStartDecision {
  /** The refusal that must stop the run before ANY write, or null. */
  refusal: AutoOcRefusal | null;
  /** The pre-run mode; every restore path re-applies this. */
  mode: 'stock' | 'advanced';
  /** The mode write this run performs before the sweep (null = none). */
  promoteTo: 'advanced' | null;
}

/**
 * The core run's first decision, made from FRESH live state and BEFORE any
 * write. It deliberately owns the promotion decision: a refusal (a curve that
 * became custom after the modal opened) must return `promoteTo: null`, so no
 * `advanced` write and no journal can precede it.
 */
export function coreRunStart(input: CoreRunStartInput): CoreRunStartDecision {
  const mode = input.liveMode ?? input.previousMode ?? 'stock';
  const refusal = input.preflight
    ?? (input.preview ? null : coreOffsetCurveRefusal(input.stockCurve, input.liveCurve));
  return {
    refusal,
    mode,
    promoteTo: refusal || mode === 'advanced' ? null : 'advanced',
  };
}

export type AutoOcSoakOutcome =
  | 'passed' | 'warning' | 'failed' | 'aborted' | 'cancelled'
  | 'unavailable' | 'no-workload' | 'timeout' | 'thermal-abort' | 'whea'
  | 'tdr' | 'artifact' | 'workload-hung' | 'driver-fault';

/** WebView2 process-failure evidence attached to a Stability run. */
export interface AutoOcRenderFault {
  /** `gpu-process-exited` / `render-process-unresponsive` / ... */
  kind: string;
  /** Wall-clock milliseconds when the host observed the event. */
  at: number | null;
  /** The Stability run id that was active at that moment. */
  runId: string | null;
}

/**
 * Outcomes that must abort the whole sweep, not only the current stage.
 * A `failed`/`warning` soak is a stage-local step-back; everything that means
 * "the evidence is unusable or the run died" ends the sweep.
 */
export const AUTO_OC_ABORT_OUTCOMES: readonly AutoOcSoakOutcome[] = [
  'thermal-abort', 'tdr', 'artifact', 'whea', 'aborted', 'timeout', 'unavailable', 'no-workload', 'workload-hung',
];

export function isAutoOcAbortOutcome(outcome: AutoOcSoakOutcome | string): boolean {
  return (AUTO_OC_ABORT_OUTCOMES as readonly string[]).includes(outcome);
}

/**
 * TDR recovery copy (Policy A). The winner/last-verified and pre-sweep
 * variants are the exact step-row details for a recovered first TDR; the
 * baseline variant is the fatal detail when no proven prior exists (the
 * stock/pre-sweep settings themselves are not stable on this GPU).
 */
export const AUTO_OC_TDR_RECOVERY_LAST_VERIFIED_DETAIL =
  'TDR occurred. Restored the last verified settings and retested.';
export const AUTO_OC_TDR_RECOVERY_PRESWEEP_DETAIL =
  'TDR occurred. Restored the pre-sweep settings and retested.';
export const AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL =
  'TDR on baseline settings - stock is not stable. Sweep aborted.';

export interface AutoOcTdrEvidenceInput {
  outcome?: string | null;
  abortReason?: string | null;
  /** New-session TDR delta for this window (NOT a lifetime total). */
  tdrDelta?: number | null;
  causes?: ReadonlyArray<{ kind: string }> | null;
}

/**
 * The recoverable-TDR predicate, intercepted BEFORE abort handling at every
 * enumerated site. Evidence ONLY: a classified tdr outcome (the classifier
 * already gates on abortReason tdr or a positive delta), a native abortReason
 * of tdr, a positive new-session tdr delta, or a runner cause recorded from
 * that same evidence. A bare aborted with none of those is NOT TDR and keeps
 * today's handling.
 *
 * tdr deliberately STAYS in AUTO_OC_ABORT_OUTCOMES as a fail-safe: any
 * unintercepted path, and every second TDR after the single recovery is
 * spent, still aborts and restores exactly as before.
 */
export function isAutoOcRecoverableTdrOutcome(
  input: AutoOcTdrEvidenceInput | string,
): boolean {
  if (typeof input === 'string') return input === 'tdr';
  if (input.outcome === 'tdr') return true;
  if (input.abortReason === 'tdr') return true;
  if (typeof input.tdrDelta === 'number' && input.tdrDelta > 0) return true;
  if (input.outcome !== 'passed'
    && (input.causes ?? []).some((cause) => cause.kind === 'tdr')) return true;
  return false;
}

/**
 * Outcomes that end the current STEP without ending the sweep on the continuous
 * core ramp: a slow window, a render-integrity mismatch, or a WHEA record.
 * These are evidence about the SETTING under test, not about the host.
 */
export const AUTO_OC_SOFT_STEP_OUTCOMES: readonly AutoOcSoakOutcome[] = [
  'artifact', 'whea', 'workload-hung',
];

export function isAutoOcSoftStepOutcome(outcome: AutoOcSoakOutcome | string): boolean {
  return (AUTO_OC_SOFT_STEP_OUTCOMES as readonly string[]).includes(outcome);
}

/**
 * The SLOW-WINDOW verdict, step-local on EVERY path.
 *
 * `workload-hung` and `workload-stalled` are the same native stop (the
 * progress watchdog: the workload stopped retiring work), and the renderer's
 * own stale-feed watchdog reports the same outcome. One slow window is
 * evidence about the setting that was live, never about the host: it ends that
 * step, the sweep steps back to the last verified value, and the sweep
 * continues. Before this, the standalone PL/voltage and final-validation soaks
 * mapped `workload-stalled` to a generic fatal `aborted` and the whole sweep
 * aborted + restored on a single slow window.
 */
export const AUTO_OC_SLOW_WINDOW_OUTCOMES: readonly AutoOcSoakOutcome[] = ['workload-hung'];

export function isAutoOcSlowWindowOutcome(outcome: AutoOcSoakOutcome | string): boolean {
  return (AUTO_OC_SLOW_WINDOW_OUTCOMES as readonly string[]).includes(outcome);
}

/** The native abort reasons that are the SAME slow-window stop. */
export function isAutoOcSlowWindowAbortReason(reason: string | null | undefined): boolean {
  return reason === 'workload-hung' || reason === 'workload-stalled';
}

/** What a VRAM window's failure means for the sweep. Shared by every runner
 *  so the same VRAM evidence is handled identically in Core, VF and Undervolt. */
export type VramFailureAction = 'pass' | 'step-back' | 'tdr-recovery' | 'fatal' | 'cancelled' | 'unverified';

export interface VramFailureEvidence {
  outcome?: string | null;
  abortReason?: string | null;
  /** Window-local deltas (never lifetime totals). */
  artifactDelta?: number | null;
  wheaDelta?: number | null;
  tdrDelta?: number | null;
  thresholdDelta?: number | null;
  driverFaultDelta?: number | null;
  samples?: number | null;
  checks?: number | null;
  allocationComplete?: boolean | null;
  /** The host ended the session during this window. */
  sessionEnded?: boolean | null;
  /** False when no session ever started running (start refused / never ran). */
  sessionStarted?: boolean | null;
  tempC?: number | null;
  abortTemperatureC?: number | null;
  causes?: ReadonlyArray<{ kind: string }> | null;
  /** Host taxonomy class for this window (null/absent = legacy host). */
  hostClass?: HostVerdictClass | null;
}

/** Native abort reasons that are evidence about the value under test (or an
 *  inconclusive window): the step fails, the sweep steps back one VRAM step
 *  and validates the kept tuple for 60 s. Never a blanket fatal. */
export const VRAM_STEP_BACK_ABORT_REASONS: readonly string[] = [
  'artifact-error', 'artifact-progress', 'whea', 'gpu-temperature', 'not-stressing',
  'workload-hung', 'workload-stalled', 'workload-error', 'driver-fault',
  'sysman-reset-required', 'sysman-memory-degraded',
];

/** One rung of the bounded failure-escalation ladder for a tuple
 * (primary tuning axis, VRAM). Rung 0 is the tuple under test; each
 * following rung reduces exactly one axis by one step. */
export interface EscalationRung {
  primary: number;
  vram: number | null;
  rung: 'top' | 'vram-1' | 'vram-2' | 'primary-1' | 'primary-2';
}

/** Soft validation recovery may only revisit VRAM rungs proved during this run.
 * Fatal events are never inputs to this ladder. The primary tuple stays fixed. */
export function planEscalationLadder(input: {
  primary: number; vram: number | null; verifiedVram: readonly number[];
}): EscalationRung[] {
  const out: EscalationRung[] = [{ primary: input.primary, vram: input.vram, rung: 'top' }];
  if (input.vram === null || !Number.isFinite(input.vram)) return out;
  const seen = new Set<number>([input.vram]);
  for (let index = input.verifiedVram.length - 1; index >= 0 && out.length < 3; index -= 1) {
    const candidate = input.verifiedVram[index];
    const previous = out[out.length - 1].vram;
    if (!Number.isFinite(candidate) || previous === null || candidate >= previous || seen.has(candidate)) continue;
    seen.add(candidate);
    out.push({ primary: input.primary, vram: candidate, rung: out.length === 1 ? 'vram-1' : 'vram-2' });
  }
  return out;
}

export function classifyVramFailure(evidence: VramFailureEvidence): VramFailureAction {
  const outcome = String(evidence.outcome ?? '');
  const reason = evidence.abortReason ?? null;
  const causes = evidence.causes ?? [];
  const positive = (value: number | null | undefined): boolean => typeof value === 'number' && value > 0;
  const tdr = outcome === 'tdr' || reason === 'tdr' || reason === 'device-removed'
    || (typeof evidence.tdrDelta === 'number' && evidence.tdrDelta > 0)
    || causes.some((cause) => cause.kind === 'tdr');
  const whea = outcome === 'whea' || reason === 'whea' || positive(evidence.wheaDelta)
    || causes.some((cause) => cause.kind === 'whea');
  const thermal = outcome === 'thermal' || outcome === 'thermal-abort' || reason === 'gpu-temperature'
    || (typeof evidence.tempC === 'number' && typeof evidence.abortTemperatureC === 'number'
      && evidence.tempC > evidence.abortTemperatureC);
  if (tdr || whea || thermal || evidence.sessionStarted === false) return 'fatal';
  if (outcome === 'cancelled') return 'cancelled';
  // Host taxonomy: a benign window never blames the setting; an inconclusive
  // one stops the ladder (never a step-down); a fatal one aborts.
  const hostClass = hostClassOf(evidence.hostClass);
  if (hostClass === 'benign') return 'pass';
  if (hostClass === 'inconclusive') return 'unverified';
  if (hostClass === 'fatal') return 'fatal';
  if (outcome === 'passed') return 'pass';
  if (reason !== null && VRAM_STEP_BACK_ABORT_REASONS.includes(reason)) return 'step-back';
  if (positive(evidence.artifactDelta) || positive(evidence.wheaDelta)
    || positive(evidence.thresholdDelta) || positive(evidence.driverFaultDelta)) return 'step-back';
  const softCauses = new Set(['artifact', 'whea', 'threshold', 'driver-fault', 'allocation-incomplete', 'load-collapse', 'unmeasured-throughput', 'clock-loss', 'early-session-end', 'reach-shortfall']);
  if (outcome !== 'passed' && causes.some((cause) => softCauses.has(cause.kind))) return 'step-back';
  if (typeof evidence.tempC === 'number' && typeof evidence.abortTemperatureC === 'number'
    && evidence.tempC > evidence.abortTemperatureC) return 'step-back';
  if (evidence.allocationComplete === false) return 'step-back';
  if (['failed', 'warning', 'health', 'thermal', 'thermal-abort', 'hung', 'workload-hung', 'driver-fault', 'artifact', 'whea'].includes(outcome)) return 'step-back';
  // A bare generic abort with no attributable evidence (and no soft delta or
  // cause) is an honest infrastructure stop, named by its detail; it is never
  // silently relabelled as VRAM instability.
  return 'fatal';
}

/**
 * The abort reasons ONE window may be retried on: the slow-window class plus
 * `workload-error`, a workload that failed before it could stress the GPU.
 *
 * Nothing else is retryable. A TDR, a driver fault, an artifact mismatch, a
 * WHEA record or a Sysman reset requirement are evidence about the HOST or the
 * driver, and repeating the same window cannot make them go away.
 */
export const AUTO_OC_RETRYABLE_WINDOW_ABORT_REASONS: readonly string[] = [
  'workload-hung', 'workload-stalled', 'workload-error',
];

export function isAutoOcRetryableWindowAbortReason(reason: string | null | undefined): boolean {
  return AUTO_OC_RETRYABLE_WINDOW_ABORT_REASONS.includes(String(reason ?? ''));
}

/**
 * Keep the first terminal soak proof, but let a LATER settled result replace a
 * terminal whose revert was still pending. A null/late running poll never
 * downgrades a terminal proof.
 */
export function preferSettledSoak<T extends AutoOcSoakStatus>(
  previous: T | null | undefined,
  next: T | null | undefined,
): T | null {
  if (!previous) return next ?? null;
  if (!next) return previous;
  if (previous.state === 'running') return next;
  const confirmed = (value: T): boolean =>
    value.revertState === 'reverted' || value.revertState === 'failed';
  // A later CONFIRMED recovery result always outranks a terminal with no
  // recovery evidence (including one still pending).
  if (confirmed(next) && !confirmed(previous)) return next;
  if (previous.revertState === 'pending' && next.state !== 'running'
    && next.revertState !== undefined && next.revertState !== null
    && next.revertState !== 'pending') {
    return next;
  }
  return previous;
}

/** Normalize the additive native count and older stored record arrays. */
export function normalizeWheaRecords(value: unknown): number | undefined {
  if (Array.isArray(value)) return value.length;
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : undefined;
}

/** Display-only advisory: never infer a readable lane from missing fields. */
export function wheaCoverageWarning(whea: AutoOcSoakStatus['whea'], warning?: AutoOcSoakStatus['wheaWarning']): string | null {
  if (!warning && whea?.available === true && whea.checked === true && whea.coverage?.continuous !== false) return null;
  const stage = warning?.stage ?? whea?.stage ?? (whea?.checked === true && whea.available === true ? 'ok' : 'unchecked');
  const reason = warning?.reasonCode ?? whea?.reasonCode;
  const messages: Record<string, string> = {
    'display-baseline': 'display-driver baseline unreadable',
    'whea-query': 'the Event Log query failed',
    'display-fault': 'display-driver fault events unreadable',
    identity: 'the GPU identity was unavailable for attribution',
    process: 'the Event Log query process failed',
    parse: 'the Event Log query returned malformed output',
    unsupported: 'this host does not support WHEA monitoring',
    unchecked: 'the hardware-error log was not checked',
    ok: 'hardware-error monitoring was interrupted',
  };
  const reasons: Record<string, string> = {
    'channel-unreadable': 'System event log unreadable',
    'provider-missing': 'this image has no WHEA provider',
    'access-denied': 'access to the System event log was denied',
    'identity-unavailable': 'the GPU identity was unavailable for attribution',
    'malformed-output': 'the Event Log query returned malformed output',
    'unsupported-host': 'this host does not support WHEA monitoring',
  };
  const message = (reason && reasons[reason]) || messages[stage] || 'hardware-error monitoring was unavailable';
  return 'WHEA log not readable (' + stage + '): ' + message + '.';
}

// ---------------------------------------------------------------------------
// Host-level failure taxonomy (native verdictClass / verdictReasons)
// ---------------------------------------------------------------------------

/**
 * The host's failure-taxonomy class for one Stability window:
 * `pass` (nothing found), `benign` (a host/measurement condition that does not
 * blame the setting), `setting` (the value under test is unstable),
 * `inconclusive` (no usable evidence - never a pass) or `fatal` (the run,
 * device or host must stop and restore).
 */
export type HostVerdictClass = 'pass' | 'benign' | 'setting' | 'inconclusive' | 'fatal';

/** One native finding: a stable code plus the class it was charged to. */
export interface HostVerdictReason {
  code?: string | null;
  class?: HostVerdictClass | string | null;
}

/** The host's per-segment note (copy/idle/short segments, sampler errors). */
export interface HostSegmentWarning {
  mode?: string | null;
  verdict?: string | null;
  failingGate?: string | null;
  segmentIndex?: number | null;
}

/**
 * Severity order. A reason may only RAISE the declared class: the renderer
 * never downgrades evidence the host published.
 */
export const HOST_VERDICT_RANK: Readonly<Record<HostVerdictClass, number>> = {
  pass: 0, benign: 1, setting: 2, inconclusive: 3, fatal: 4,
};

export function hostClassOf(value: unknown): HostVerdictClass | null {
  const text = typeof value === 'string' ? value.trim().toLowerCase() : '';
  return text === 'pass' || text === 'benign' || text === 'setting' || text === 'inconclusive' || text === 'fatal'
    ? text : null;
}

export function hostVerdictReasons(status: AutoOcSoakStatus | null | undefined): HostVerdictReason[] {
  return Array.isArray(status?.verdictReasons) ? status!.verdictReasons! : [];
}

/**
 * The effective host class: the declared `verdictClass` raised by the highest
 * reason class. Null when the host published neither - a legacy host keeps the
 * old behavior exactly.
 */
export function hostVerdictOf(status: AutoOcSoakStatus | null | undefined): HostVerdictClass | null {
  let highest = hostClassOf(status?.verdictClass);
  for (const reason of hostVerdictReasons(status)) {
    const klass = hostClassOf(reason?.class);
    if (klass !== null && (highest === null || HOST_VERDICT_RANK[klass] > HOST_VERDICT_RANK[highest])) highest = klass;
  }
  return highest;
}

/** Short renderer copy for a native verdict reason code. */
export const HOST_REASON_TEXT: Readonly<Record<string, string>> = {
  'tdr': 'Failed: TDR/device removed',
  'device-removed': 'Failed: TDR/device removed',
  'whea': 'Failed: WHEA hardware error',
  'driver-fault': 'Failed: display driver fault',
  'sysman-reset': 'Failed: Sysman device reset required',
  'sysman-reset-required': 'Failed: Sysman device reset required',
  'sysman-degraded': 'Failed: Sysman memory degraded',
  'sysman-memory-degraded': 'Failed: Sysman memory degraded',
  'artifact': 'Failed: artifact mismatch',
  'artifact-mismatch': 'Failed: artifact mismatch',
  'threshold': 'Failed: power/temperature limit',
  'gpu-temperature': 'Failed: GPU temperature limit',
  'workload-hung': 'Failed: workload stopped',
  'workload-stalled': 'Failed: workload stopped',
  'workload-error': 'Unverified: workload error',
  'artifact-checks-zero': 'Unverified: no artifact checks',
  'fresh-ratio-low': 'Unverified: stale samples',
  'missing-metrics': 'Unverified: telemetry missing',
  'allocation-incomplete': 'Unverified: VRAM allocation incomplete',
  'no-proof': 'Unverified: no sample/check proof',
  'unmeasured-throughput': 'Unverified: throughput unmeasured',
  'load-collapse': 'Unverified: workload not loading the GPU',
  'early-session-end': 'Unverified: session ended early',
  'timeout': 'Unverified: no terminal status',
  'no-workload': 'Unverified: run unavailable',
  'unavailable': 'Unverified: run unavailable',
  'render-fault': 'Unverified: UI process fault',
  'segment-copy-evidence': 'host note: copy engine not measured',
  'segment-idle': 'host note: idle segment',
  'segment-short': 'host note: segment too short',
  'driver-sampler-errors': 'host note: driver sampler error',
  'sysman-unreadable': 'host note: device-health lane unreadable',
};

export function hostReasonText(code: unknown): string | null {
  const key = typeof code === 'string' ? code.trim().toLowerCase() : '';
  return key.length > 0 ? HOST_REASON_TEXT[key] ?? null : null;
}

/** The note text without a leading `host note:` marker, for prefixed copy. */
export function hostNoteBody(note: string | null | undefined): string {
  return String(note ?? '').trim().replace(/^host note:\s*/i, '').trim();
}

/** The reason code as displayable text: the shared copy, else the raw code. */
export function hostReasonLabel(code: unknown): string | null {
  const raw = typeof code === 'string' ? code.trim() : '';
  if (!raw) return null;
  return hostReasonText(raw) ?? raw;
}

export function hostSegmentNote(status: AutoOcSoakStatus | null | undefined): string | null {
  const warning = status?.segmentWarning;
  if (!warning) return null;
  const parts: string[] = [];
  if (typeof warning.segmentIndex === 'number' && Number.isFinite(warning.segmentIndex)) parts.push('segment ' + warning.segmentIndex);
  if (warning.mode) parts.push(String(warning.mode));
  if (warning.verdict) parts.push(String(warning.verdict));
  if (warning.failingGate) parts.push('gate ' + warning.failingGate);
  return parts.length > 0 ? 'host note: ' + parts.join(' ') : null;
}

/**
 * One-line host note naming EVERY published reason (deduped), plus missing
 * telemetry and the segment note. Null when the host published nothing.
 */
export function hostVerdictNote(status: AutoOcSoakStatus | null | undefined): string | null {
  const parts: string[] = [];
  const push = (text: string | null): void => { if (text && !parts.includes(text)) parts.push(text); };
  for (const reason of hostVerdictReasons(status)) push(hostReasonLabel(reason?.code));
  const missing = Array.isArray(status?.missingMetrics)
    ? status!.missingMetrics!.filter((metric) => typeof metric === 'string' && metric.trim().length > 0)
    : [];
  if (missing.length > 0) push('Unverified: telemetry missing (' + missing.join(', ') + ')');
  push(hostSegmentNote(status));
  return parts.length > 0 ? parts.join(' · ') : null;
}

export interface AutoOcSoakStatus {
  /** Host-issued lease of the run this status describes. */
  runnerLease?: { runId?: string; generation?: number } | null;
  wheaRecords?: number | readonly unknown[];
  wheaWarning?: import('../types.ts').WheaWarning | null;
  /** Terminal marker: any value other than 'running' ends the soak. */
  state?: 'running' | 'completed' | 'aborted' | string | null;
  outcome?: string | null;
  sampleCount?: number | null;
  thresholdBreaches?: number | null;
  abortReason?: string | null;
  metrics?: {
    currentTempC?: number | null;
    /** Report-only VRAM temperature for the same window; never gates a step. */
    vramTempC?: number | null;
    vramClockMhz?: number | null;
  } | null;
  /** A monitor that could not be read is NOT a clean zero. */
  whea?: {
    errorCount?: number | null;
    baselineErrorCount?: number | null;
    available?: boolean | null;
    checked?: boolean | null;
    stage?: string | null;
    reasonCode?: string | null;
    records?: number | null;
    coverage?: import('../types.ts').WheaCoverage | null;
    error?: string | null;
  } | null;
  /** False when the VRAM workload never reached its allocation target. */
  vramAllocationComplete?: boolean | null;
  /** Read-only fault lane: unavailable is "not verified", never a pass. */
  sysman?: {
    available?: boolean | null;
    error?: string | null;
    requiresReset?: boolean | null;
    bdf?: string | null;
  } | null;
  driverFaultCount?: number | null;
  tdrCount?: number | null;
  artifactErrorCount?: number | null;
  /** Artifact readback comparisons the workload performed during the soak. */
  artifactChecks?: number | null;
  /** Probe coverage the host published for the run (report field). */
  probeCoverage?: {
    checks?: number | null;
    checksPerSec?: number | null;
    windowSec?: number | null;
  } | null;
  /** Cumulative unique-DRAM bytes the workload retired (the honest counter). */
  workloadUniqueBytes?: number | null;
  /** Unique-DRAM bytes/second the host published (a since-start average). */
  workloadUniqueBytesPerSec?: number | null;
  /** 'unique' when the host publishes a DRAM-comparable figure. */
  workloadBandwidthBasis?: string | null;
  /** Workload ring depth: frames submitted but not yet retired. */
  workloadFramesInFlight?: number | null;
  /** WebView2 process-failure evidence recorded while the run was active. */
  renderFaults?: AutoOcRenderFault[] | null;
  abortDetails?: {
    source?: string | null;
    kind?: string | null;
    at?: number | null;
    runId?: string | null;
    renderFaults?: AutoOcRenderFault[] | null;
  } | null;
  /** Host taxonomy (S1): the class it charged this window to, the individual
   *  reasons, and the measurement gaps behind them. Absent = a legacy host:
   *  every consumer keeps its old behavior exactly. */
  missingMetrics?: string[] | null;
  freshSampleCount?: number | null;
  verdictClass?: HostVerdictClass | null;
  verdictReasons?: HostVerdictReason[] | null;
  segmentWarning?: HostSegmentWarning | null;
  /** Contract B1 revert fields carried through the modal's live adapter. */
  revertState?: 'none' | 'pending' | 'reverted' | 'failed' | 'unavailable' | string | null;
  reverted?: boolean | null;
  revertTarget?: 'stock' | 'lkg' | string | null;
  revertError?: string | null;
}

/**
 * The most recent WebView2 process-failure evidence on a run, if any.
 * The host writes it both as a top-level `renderFaults` list and inside
 * `abortDetails`; either form is accepted.
 */
export function renderFaultEvidence(status: AutoOcSoakStatus | null | undefined): AutoOcRenderFault | null {
  const fromList = Array.isArray(status?.renderFaults) ? status!.renderFaults! : [];
  const fromDetails = Array.isArray(status?.abortDetails?.renderFaults)
    ? status!.abortDetails!.renderFaults! : [];
  const list = fromList.length > 0 ? fromList : fromDetails;
  const last = list.length > 0 ? list[list.length - 1] : null;
  if (last && typeof last.kind === 'string' && last.kind.length > 0) {
    return {
      kind: last.kind,
      at: typeof last.at === 'number' && Number.isFinite(last.at) ? last.at : null,
      runId: typeof last.runId === 'string' ? last.runId : null,
    };
  }
  const details = status?.abortDetails;
  if (details && typeof details.kind === 'string' && details.kind.length > 0
    && (details.source === 'webview2' || status?.abortReason === 'driver-fault')) {
    return {
      kind: details.kind,
      at: typeof details.at === 'number' && Number.isFinite(details.at) ? details.at : null,
      runId: typeof details.runId === 'string' ? details.runId : null,
    };
  }
  return null;
}

/**
 * Unique-DRAM traffic below which a window is NOT stressing the GPU.
 *
 * The stress workload plans 70-92 % of the B580's 456 GB/s DRAM peak, so a
 * window in the tens of GB/s is the signature of a workload that stalled or
 * throttled: the soak proves nothing about the setting it was testing. 50 GB/s
 * is ~11 % of peak - deliberately conservative, because a window this slow can
 * never be a validated tuning.
 */
export const AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC = 50_000_000_000;
export const CURVE_SWEEP_STRESS_FRACTION = 0.5;
/** Throughput is measurable only when the window exceeds this duration. */
export const AUTO_OC_STRESS_MIN_WINDOW_MS = 3000;

export interface AutoOcStressEvidenceInput {
  minBytesPerSec?: number | null;
  /** Unique bytes retired DURING the window (a cumulative-counter delta). */
  uniqueBytes?: number | null;
  /** The window's real wall time in ms. */
  elapsedMs?: number | null;
  /** The host's since-start rate; retained for compatibility, not window evidence. */
  publishedBytesPerSec?: number | null;
  framesInFlight?: number | null;
  /** `probeCoverage.checksPerSec` when the host published it, else derived. */
  checksPerSec?: number | null;
  /** 3D-engine utilization of the window, when known (`~100 %` = busy). */
  percent3d?: number | null;
}

export interface AutoOcStressEvidence {
  /** The window carried enough evidence for a throughput verdict. */
  measured: boolean;
  /** The whole window stayed under the floor while the GPU was busy. */
  collapsed: boolean;
  bytesPerSec: number | null;
  framesInFlight: number | null;
  checksPerSec: number | null;
  /** "1.2 checks/s · 128 GB/s unique · 3 frames in flight". */
  summary: string;
  /** The sentence that must replace a pass verdict, or null. */
  inconclusive: string | null;
}

function finiteOrNull(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function formatRate(bytesPerSec: number): string {
  const gb = bytesPerSec / 1e9;
  const shown = gb < 10 ? Math.round(gb * 10) / 10 : Math.round(gb);
  return shown + ' GB/s';
}

/**
 * The window's load evidence, from what the host actually measured.
 *
 * The per-window rate is derived from the CUMULATIVE `workloadUniqueBytes`
 * delta, because the published `workloadUniqueBytesPerSec` is a since-start
 * average: on a long shared session it would hide a window that collapsed
 * halfway through. A since-start rate cannot prove a window's load.
 */
export function autoOcStressEvidence(
  input: AutoOcStressEvidenceInput,
): AutoOcStressEvidence {
  const bytes = finiteOrNull(input.uniqueBytes);
  const ms = finiteOrNull(input.elapsedMs);
  const derived = bytes !== null && bytes >= 0 && ms !== null && ms >= 1000
    ? bytes / (ms / 1000)
    : null;
  const rate = derived;
  const framesInFlight = finiteOrNull(input.framesInFlight);
  const checksPerSec = finiteOrNull(input.checksPerSec);
  const measured = rate !== null && ms !== null && ms > AUTO_OC_STRESS_MIN_WINDOW_MS;
  // "At ~100 % 3d" is what makes low memory traffic a COLLAPSE rather than a
  // legitimately compute-bound window. An unknown utilization is treated as
  // busy: the workload is a bandwidth sweep, so its own traffic is the floor.
  const percent3d = finiteOrNull(input.percent3d);
  const busy = percent3d === null || percent3d >= 90;
  const floor = finiteOrNull(input.minBytesPerSec) ?? AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC;
  const collapsed = measured && rate !== null && rate < floor && busy;
  const parts: string[] = [];
  if (checksPerSec !== null) parts.push(checksPerSec.toFixed(1) + ' checks/s');
  if (rate !== null) parts.push(formatRate(rate) + ' unique');
  if (framesInFlight !== null) {
    parts.push(framesInFlight + (framesInFlight === 1 ? ' frame' : ' frames') + ' in flight');
  }
  return {
    measured,
    collapsed,
    bytesPerSec: rate,
    framesInFlight,
    checksPerSec,
    summary: parts.length > 0 ? parts.join(' · ') : 'no throughput evidence',
    inconclusive: collapsed && rate !== null
      ? 'Inconclusive: the workload was not stressing the GPU ('
        + formatRate(rate) + ' unique traffic in the window, under the '
        + formatRate(floor) + ' floor). This window is not a validated tuning.'
      : null,
  };
}

/** Classify one completed (or aborted) soak using the stability test data. */
function classifyAutoOcSoakBase(
  status: AutoOcSoakStatus | null | undefined,
  abortTemperatureC = AUTO_OC_ABORT_TEMP_C,
  /** The window's nominal length, used only to report checks/second. */
  windowSeconds?: number,
): { outcome: AutoOcSoakOutcome; detail: string } {
  if (!status) return { outcome: 'unavailable', detail: 'The stability run returned no status.' };
  const temperature = Number(status.metrics?.currentTempC);
  if (Number.isFinite(temperature) && temperature > abortTemperatureC) {
    return { outcome: 'thermal-abort', detail: 'GPU reached ' + temperature + ' °C (limit ' + abortTemperatureC + ' °C).' };
  }
  // A still-running snapshot is not evidence, whatever its counters say.
  if (status.state === 'running') {
    return { outcome: 'unavailable', detail: 'The Stability run is still running. A partial window is not a pass.' };
  }
  // The Sysman device-health lane is ADVISORY: on cards whose Level Zero
  // `stype` constants are unverified it is permanently unreadable, so gating
  // a window on it made live runs unrunnable. An unavailable lane is recorded
  // by the caller (SYS_LANE_ADVISORY) and never turns a window into "not
  // verified". An AVAILABLE lane that requires a reset still aborts below.
  if (status.abortReason === 'sysman-reset-required') {
    return {
      outcome: 'aborted',
      detail: 'Sysman required a device reset (' + (status.sysman?.bdf ?? 'the GPU')
        + '). This window is not verified.',
    };
  }
  const renderFault = renderFaultEvidence(status);
  const driverFaults = Number(status.driverFaultCount ?? 0);
  if (renderFault || driverFaults > 0 || status.abortReason === 'driver-fault') {
    // A WebView2 process failure can corrupt the visible output while every
    // workload counter stays clean. It fails THIS window (the sweep steps the
    // axis back and retests) instead of aborting the whole sweep.
    return {
      outcome: 'driver-fault',
      detail: renderFault
        ? 'WebView2 ' + renderFault.kind + ' during the stability test. Counters cannot clear it.'
        : driverFaults > 0
          ? driverFaults + ' Display driver fault(s) during the stability test.'
          : 'A Display driver fault occurred during the stability test.',
    };
  }
  const reason = status.abortReason ?? null;
  const tdr = Number(status.tdrCount ?? 0);
  if (tdr > 0 || reason === 'tdr') {
    return {
      outcome: 'tdr',
      detail: tdr > 0
        ? tdr + ' TDR / device-removed event(s) during the stability test.'
        : 'The run aborted on a GPU hang / TDR.',
    };
  }
  const artifacts = Number(status.artifactErrorCount ?? 0);
  const checks = Number(status.artifactChecks ?? 0);
  if (artifacts > 0 || reason === 'artifact-error') {
    return {
      outcome: 'artifact',
      detail: (artifacts > 0 ? artifacts + ' artifact/readback mismatch(es)' : 'An artifact readback mismatch')
        + (checks > 0 ? ' of ' + checks + ' check(s)' : '') + ' during the stability test.',
    };
  }
  // The status carries the monitor's LIFETIME total; only the delta since the
  // run started is evidence for this stability test (pre-existing records are common).
  const wheaTotal = Number(status.whea?.errorCount ?? 0);
  const wheaBaseline = Number(status.whea?.baselineErrorCount ?? 0);
  const wheaDelta = Number.isFinite(wheaTotal) && Number.isFinite(wheaBaseline)
    ? Math.max(0, wheaTotal - wheaBaseline)
    : 0;
  if (wheaDelta > 0 || reason === 'whea') {
    return {
      outcome: 'whea',
      detail: wheaDelta > 0
        ? wheaDelta + ' new WHEA record(s) during the stability test (monitor total ' + wheaTotal + ').'
        : 'The run aborted on a WHEA error.',
    };
  }
  // A progress-watchdog stop is the SAME verdict on every path: the workload
  // stopped retiring work, so this window is inconclusive and the sweep steps
  // back to the last verified value. It is never a pass and never a sweep-wide
  // abort (`workload-stalled` used to fall through to the generic 'aborted'
  // below and killed the whole run).
  if (isAutoOcSlowWindowAbortReason(reason)) {
    return {
      outcome: 'workload-hung',
      detail: 'Workload stopped retiring work (' + reason + '). Step inconclusive.',
    };
  }
  if (reason === 'workload-error') {
    return { outcome: 'aborted', detail: 'The stress workload failed (workload-error). The stability test proved nothing.' };
  }
  if (reason) return { outcome: 'aborted', detail: String(reason) };
  if (status.state === 'aborted') {
    return { outcome: 'aborted', detail: 'The stability run aborted before the stability test completed.' };
  }
  const breaches = Number(status.thresholdBreaches ?? 0);
  const samples = Number(status.sampleCount ?? 0);
  const outcome = status.outcome ?? null;
  if (outcome === 'failed' || outcome === 'aborted' || outcome === 'cancelled'
    || outcome === 'unavailable' || outcome === 'no-workload') {
    return { outcome: outcome as AutoOcSoakOutcome, detail: 'Stability outcome: ' + outcome + '.' };
  }
  if (breaches > 0) return { outcome: 'warning', detail: breaches + ' threshold breach(es).' };
  // A native warning is a stage-local result (step back and continue), not a
  // dead-run outcome.
  if (outcome === 'warning') {
    return { outcome: 'warning', detail: 'The stability test reported a warning for this window.' };
  }
  const completed = outcome === 'passed' || outcome === 'completed' || outcome === null;
  if (completed && samples > 0 && checks > 0) {
    const rate = typeof windowSeconds === 'number' && Number.isFinite(windowSeconds) && windowSeconds > 0
      ? checks / windowSeconds : null;
    return {
      outcome: 'passed',
      detail: 'No crash, TDR' + (wheaCoverageWarning(status.whea, status.wheaWarning) ? '' : ', WHEA') + ' or threshold breach in the window. No artifact was observed by the stress probe ('
        + checks + ' check' + (checks === 1 ? '' : 's')
        + (rate === null ? '' : ', ' + rate.toFixed(1) + '/s')
        + '). Visually observed corruption is outside this probe\'s coverage.',
    };
  }
  if (completed && samples > 0) {
    return { outcome: 'unavailable', detail: 'The artifact probe did not run, so this step is not verified.' };
  }
  return { outcome: 'unavailable', detail: 'The run produced no usable samples.' };
}

export interface AutoOcSoakClassification {
  outcome: AutoOcSoakOutcome;
  detail: string;
  /** The host taxonomy class this window carried (null/absent = legacy host). */
  hostClass?: HostVerdictClass | null;
  /** The host's short note (benign rows show it). */
  hostNote?: string | null;
}

/** Guard: never downgrade a window whose counters already prove a hard fault. */
function hostHardCounters(status: AutoOcSoakStatus): boolean {
  return Number(status.thresholdBreaches ?? 0) > 0
    || Number(status.artifactErrorCount ?? 0) > 0
    || Number(status.tdrCount ?? 0) > 0
    || Number(status.driverFaultCount ?? 0) > 0;
}

/**
 * Classify one completed (or aborted) soak using the stability test data and,
 * when the host publishes it, its failure-taxonomy class.
 *
 * The host class only ever narrows what the legacy evidence says:
 * - benign downgrades a bare `warning` (or a Sysman-unreadable `unavailable`
 *   with samples) to a pass WITH a note - only when the declared class is
 *   benign and no reason raised it;
 * - inconclusive transports a non-hard window as `unavailable` so every ladder
 *   stops and the row is shown unverified ("Unverified: ...");
 * - setting/fatal keep the legacy mapping.
 * An absent class returns the legacy classification unchanged.
 */
export function classifyAutoOcSoak(
  status: AutoOcSoakStatus | null | undefined,
  abortTemperatureC = AUTO_OC_ABORT_TEMP_C,
  windowSeconds?: number,
): AutoOcSoakClassification {
  const base = classifyAutoOcSoakBase(status, abortTemperatureC, windowSeconds);
  const hostClass = hostVerdictOf(status);
  if (hostClass === null || hostClass === 'pass') return base;
  const reasonNote = hostVerdictNote(status);
  if (hostClass === 'benign') {
    const declared = hostClassOf(status?.verdictClass);
    const reasons = hostVerdictReasons(status);
    const onlySysmanUnreadable = reasons.length > 0 && reasons.every((reason) =>
      String(reason?.code ?? '').trim().toLowerCase() === 'sysman-unreadable');
    const samples = Number(status?.sampleCount ?? 0);
    const downgradable = declared === 'benign'
      && !hostHardCounters(status as AutoOcSoakStatus)
      && (base.outcome === 'warning'
        || (base.outcome === 'unavailable' && onlySysmanUnreadable && samples > 0));
    if (downgradable) {
      const note = reasonNote ?? 'host-reported benign condition';
      return {
        outcome: 'passed',
        detail: 'Host note: ' + (hostNoteBody(note) || 'benign condition') + ' The setting was not blamed.',
        hostClass, hostNote: note,
      };
    }
    return { ...base, hostClass, ...(reasonNote ? { hostNote: reasonNote } : {}) };
  }
  if (hostClass === 'inconclusive') {
    if (base.outcome === 'passed' || base.outcome === 'warning' || base.outcome === 'unavailable' || base.outcome === 'aborted') {
      return {
        outcome: 'unavailable',
        detail: 'Unverified: ' + (hostNoteBody(reasonNote) || 'the host window was inconclusive') + '.',
        hostClass,
      };
    }
    return { ...base, hostClass };
  }
  if (hostClass === 'setting') {
    if (base.outcome === 'passed') {
      return {
        outcome: 'warning',
        detail: 'Host verdict: the setting under test is unstable.'
          + (reasonNote ? ' ' + reasonNote + '.' : ''),
        hostClass,
      };
    }
    return { ...base, hostClass };
  }
  // fatal: a window that looked clean must still stop the run.
  if (base.outcome === 'passed' || base.outcome === 'warning' || base.outcome === 'unavailable') {
    return {
      outcome: 'aborted',
      detail: 'Host verdict: a fatal run condition.'
        + (reasonNote ? ' ' + reasonNote + '.' : ''),
      hostClass,
    };
  }
  return { ...base, hostClass };
}

// ---------------------------------------------------------------------------
// Crash-recovery capability tri-state + bounded re-read (pure, DOM-free)
// ---------------------------------------------------------------------------

/**
 * What the UI may claim about the frequency-offset control after a crash.
 *
 * - `supported`: a FRESH read proved the control and a usable range.
 * - `unsupported`: a fresh successful read proved there is no usable control,
 *   with no crash context and no pending journal to explain it away.
 * - `unavailable`: the read failed, or it came back unsupported while a crash
 *   context / pending journal exists. The UI must never turn that into
 *   "this GPU has no frequency offset": it cannot prove driver truth.
 */
export type AutoOcOffsetStatus = 'supported' | 'unsupported' | 'unavailable';

/** The caption for `unavailable` - never the unsupported driver claim. */
export const AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE = 'Frequency control is currently unavailable.';

export interface AutoOcOffsetStatusInput {
  /** The capabilities read itself succeeded. */
  readOk: boolean;
  /** `controls.gpuFreqOffset === true` from that read. */
  supported: boolean;
  /** `ranges.gpuFreqOffsetMhz` from that read. */
  range: AutoOcRange | null | undefined;
  /** A crash/interrupted-run context exists for this GPU. */
  crashContext?: boolean;
  /** A pending sweep journal belongs to this GPU. */
  pendingJournal?: boolean;
}

/** A range the planner can actually use (finite bounds, positive ceiling). */
export function autoOcUsableRange(range: AutoOcRange | null | undefined): boolean {
  return !!range && Number.isFinite(Number(range.min)) && Number.isFinite(Number(range.max))
    && Number(range.max) > 0;
}

/**
 * Tri-state capability of the core frequency offset control: the control is
 * supported AND a range exists with a finite positive maximum.
 *
 * A true/false answer is only claimed from a successful capabilities read;
 * an unreadable payload is null (unknown), never "unsupported". The
 * Overclock preflight row and its admission predicate both call this.
 */
export function autoOcCoreOffsetUsable(supported: boolean, range: AutoOcRange | null | undefined): boolean {
  return supported && !!range
    && Number.isFinite(Number(range.max)) && Number(range.max) > 0;
}

/** The tri-state wrapper: an unreadable capabilities payload is unknown. */
export function autoOcCoreOffsetCapability(input: {
  capsReadable: boolean;
  supported: boolean;
  range: AutoOcRange | null | undefined;
}): boolean | null {
  if (!input.capsReadable) return null;
  return autoOcCoreOffsetUsable(input.supported, input.range);
}

/**
 * Tri-state zero check for the core offsets.
 *
 * `true` only when a live read proved BOTH offsets are zero, `false` when
 * either is non-zero, and `null` when either value is missing or unreadable.
 * Unknown is never a pass: the caller must render it as unknown, not `✓`.
 */
export function coreOffsetsZero(
  freqMhz: number | null | undefined,
  voltV: number | null | undefined,
): boolean | null {
  const freqKnown = typeof freqMhz === 'number' && Number.isFinite(freqMhz);
  const voltKnown = typeof voltV === 'number' && Number.isFinite(voltV);
  if (!freqKnown || !voltKnown) return null;
  return freqMhz === 0 && voltV === 0;
}

/**
 * Classify the frequency-offset control from ONE read plus the crash context.
 * A failed read is always `unavailable`; an unsupported answer is only
 * accepted as `unsupported` when nothing (a crash, a pending journal) makes an
 * unreadable control the likelier explanation.
 */
export function autoOcOffsetStatus(input: AutoOcOffsetStatusInput): AutoOcOffsetStatus {
  if (!input.readOk) return 'unavailable';
  if (input.supported && autoOcUsableRange(input.range)) return 'supported';
  if (input.crashContext === true || input.pendingJournal === true) return 'unavailable';
  return 'unsupported';
}

/**
 * The refusal the crash-recovery tri-state imposes on admission.
 *
 * An 'unavailable' control blocks every start (Run and VF) with the honest
 * sentence: stale cached caps must never keep a CTA enabled while the dial
 * already says the control is unavailable. A more specific existing refusal
 * (identity, not-stock, fan, ...) is kept - it blocks anyway - except the
 * unproven "no writable frequency offset" claim, which is replaced.
 */
export function autoOcRecoveryRefusal(
  offsetStatus: AutoOcOffsetStatus,
  refusal: AutoOcRefusal | null,
): AutoOcRefusal | null {
  if (offsetStatus !== 'unavailable') return refusal;
  if (refusal !== null && refusal.code !== 'no-frequency-offset') return refusal;
  return { code: 'frequency-unavailable', message: AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE };
}

/**
 * The one-step retest plan: re-apply a verified core value (the caller's
 * verified-curve hook handles a VF tuple) and let the runner's existing 60 s
 * final validation judge it. Every other stage is explicitly skipped with NO
 * current value, so a retest can never rewrite PL/voltage/VRAM just because
 * they happened to be live.
 *
 * The core stage carries NO planned step rows: the retest's one row is the
 * final validation emitted by the runner, so the dial denominator matches
 * what a retest can actually emit (no reserved sweep/retest rows it would
 * never fill).
 */
export function autoOcRetestPlan(plan: AutoOcStagedPlan | null, coreMhz: number): AutoOcStagedPlan {
  const core = plan?.stages.find((stage) => stage.stage === 'core') ?? null;
  const skippedForRetest = (
    stage: AutoOcStageName, label: string, units: AutoOcStageUnits, control: AutoOcStagePlan['control'],
  ): AutoOcStagePlan => ({
    stage, label, units, control, supported: false, skipReason: 'excluded', current: null,
    steps: [], stepSize: 0, limit: null,
    skipDetail: 'Not part of the retest - only the last verified settings are re-tested.',
    soakSeconds: autoOcStageSoakSeconds(stage),
  });
  const value = Number.isFinite(coreMhz) ? coreMhz : 0;
  return {
    stages: [
      skippedForRetest('pl', 'Power limit', 'W', 'powerLimitW'),
      skippedForRetest('voltage', 'Voltage offset', 'V', 'gpuVoltOffsetV'),
      {
        stage: 'core', label: 'Core offset', units: 'MHz', control: 'gpuFreqOffsetMhz',
        supported: true, skipReason: null, current: 0,
        // The value is applied by the retest itself, not by a planned step
        // row: a row here would stay pending forever beside the validation.
        steps: [], stepSize: Math.max(1, Number(core?.stepSize) || AUTO_OC_STEP_MHZ),
        limit: value, skipDetail: null, soakSeconds: AUTO_OC_CORE_SOAK_SEC,
      },
      skippedForRetest('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts'),
    ],
    soakSeconds: plan?.soakSeconds ?? AUTO_OC_SOAK_SEC,
    abortTemperatureC: plan?.abortTemperatureC ?? AUTO_OC_ABORT_TEMP_C,
  };
}

/**
 * The bounded re-read delays: the first attempt is immediate, then 250 ms and
 * 750 ms later. Exactly three attempts - no background polling.
 */
export const AUTO_OC_CAPS_RETRY_DELAYS_MS: readonly number[] = [0, 250, 750];

/**
 * The ONE announced result of a Re-check GPU action. An aborted re-read has no
 * verdict (its surface is gone); anything other than a proven supported read
 * stays "Still unavailable." - never the unsupported driver claim.
 */
export function autoOcRecheckAnnouncement(
  result: 'ok' | 'failed' | 'aborted',
  status: AutoOcOffsetStatus,
): string | null {
  if (result === 'aborted') return null;
  return result === 'ok' && status === 'supported'
    ? 'GPU control is available again.'
    : 'Still unavailable.';
}

export type AutoOcCapsRetryResult<T> =
  | { ok: true; value: T; attempts: number }
  | { ok: false; aborted: boolean; attempts: number; error: string | null };

export interface AutoOcCapsRetryInput<T> {
  read(): Promise<T>;
  sleep(ms: number): Promise<void>;
  /** True once the modal closed or the selected device changed. */
  aborted(): boolean;
  delaysMs?: readonly number[];
}

/**
 * Re-read a capability payload at most three times (0/250/750 ms apart).
 *
 * The loop ends on the first success, the last failure, or an abort (modal
 * closed / device changed), whichever comes first. A result that arrives after
 * an abort is discarded: it belongs to a surface that no longer exists. There
 * is no background polling - nothing outlives this call.
 */
export async function readAutoOcCapsWithRetry<T>(
  input: AutoOcCapsRetryInput<T>,
): Promise<AutoOcCapsRetryResult<T>> {
  const delays = (input.delaysMs ?? AUTO_OC_CAPS_RETRY_DELAYS_MS).slice(0, 3);
  const schedule = delays.length > 0 ? delays : [0];
  let attempts = 0;
  let error: string | null = null;
  for (const delay of schedule) {
    if (input.aborted()) return { ok: false, aborted: true, attempts, error };
    const wait = Number.isFinite(delay) ? Math.max(0, delay) : 0;
    if (wait > 0) {
      await input.sleep(wait);
      if (input.aborted()) return { ok: false, aborted: true, attempts, error };
    }
    attempts += 1;
    try {
      const value = await input.read();
      // A read that completed after the modal closed/device changed belongs
      // to nobody: never paint it as the live selection's capabilities.
      if (input.aborted()) return { ok: false, aborted: true, attempts, error };
      return { ok: true, value, attempts };
    } catch (caught) {
      error = caught instanceof Error ? caught.message : String(caught);
    }
  }
  return { ok: false, aborted: false, attempts, error };
}
