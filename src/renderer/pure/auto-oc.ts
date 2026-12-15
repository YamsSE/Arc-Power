import { controlDisplay } from './slider.ts';
import type { RangeInfo } from '../types.ts';
import { coreOffsetCurveRefusal } from './vf-scan.ts';
import type { VfCurvePoint } from './vf-curve.ts';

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
// step followed by a 60 s final validation at the last passing step.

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
 * page cannot drift from the final validation's own cadence.
 */
export const AUTO_OC_CADENCE_MS = 600;
/** Bounded step-down retests after a failed final validation. */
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
  const targetCap = Math.max(0, Number(options.vramTargetMhz ?? AUTO_OC_VRAM_TARGET_MHZ));
  const requestedStep = Math.max(1, Math.abs(Number(options.vramStepMhz ?? AUTO_OC_VRAM_STEP_MHZ)));
  const current = Number.isFinite(input.current) ? Number(input.current) : null;
  if (options.includeVram === false) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'excluded', current, requestedStep);
  if (!input.supported || !input.range) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'unsupported', current, requestedStep);
  const min = Number(input.range.min);
  const max = Number(input.range.max);
  if (!Number.isFinite(min) || !Number.isFinite(max) || max <= min) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'degenerate', current, requestedStep);
  }
  if (current === null) return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'unknown-current', null, requestedStep);
  const target = Math.min(targetCap, max);
  if (target <= current + 1e-9) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'at-ceiling', current, requestedStep,
      { vramTargetMhz: target });
  }
  const deviceStep = Math.abs(Number(input.range.step ?? 0)) > 0 ? Math.abs(Number(input.range.step)) : 1;
  const step = Math.max(requestedStep, deviceStep);
  const steps: number[] = [];
  for (let candidate = current + step; candidate <= target + 1e-9; candidate += step) {
    const snapped = round(snapToDeviceGrid(candidate, min, step), 3);
    if (snapped <= current + 1e-9) continue;
    if (snapped > target + 1e-9) break;
    steps.push(snapped);
  }
  const unique = dedupeSorted(steps);
  if (unique.length === 0) {
    return skipped('vram', 'VRAM clock', 'MHz', 'vramFreqOffsetGts', 'at-ceiling', current, step,
      { vramTargetMhz: target });
  }
  return {
    stage: 'vram', label: 'VRAM clock', units: 'MHz', control: 'vramFreqOffsetGts',
    supported: true, skipReason: null, current,
    steps: unique, stepSize: step, limit: target,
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
    const gts = /gts|gt\/s|gtps/i.test(units)
      || (!/mhz/i.test(units) && Math.abs(Number(range.max)) <= 100);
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
  stabilityRunning: boolean;
  /** Optional capability rows for the preflight checklist. */
  powerLimitSupported?: boolean;
  voltageSupported?: boolean;
}

export interface AutoOcRefusal { code: string; message: string }

/** Mirrors the native preflight; returns the first refusal or null. */
export function autoOcPreflight(facts: AutoOcFacts): AutoOcRefusal | null {
  if (!facts.battlemage) return { code: 'not-b-series', message: 'Auto Tuning is available on Intel Arc B-series graphics only.' };
  if (facts.autoTuningModel === null) {
    return { code: 'unsupported-model', message: 'Auto Tuning is available on Intel Arc B570 and B580 graphics only.' };
  }
  if (facts.integrated || facts.mobile) return { code: 'integrated-mobile', message: 'Auto Tuning does not run on integrated, mobile or hybrid graphics.' };
  if (!facts.offsetSupported || !facts.offsetRange || !Number.isFinite(facts.offsetRange.max) || facts.offsetRange.max <= 0) {
    return { code: 'no-frequency-offset', message: 'This GPU does not expose a writable frequency offset.' };
  }
  if (facts.liveOffsetMhz !== 0) return { code: 'not-stock', message: 'Reset the GPU to stock (0 MHz) before running Auto-OC.' };
  if (facts.fanControl && facts.fanMode !== 'auto') return { code: 'fan-not-auto', message: 'Set the fan to Auto before running Auto-OC.' };
  if (facts.activeProfile) return { code: 'manual-profile-active', message: 'Deactivate the saved profile on this GPU before running Auto-OC.' };
  if (facts.arcSleepActive) return { code: 'arc-sleep-active', message: 'Stop Arc Sleep before running Auto-OC.' };
  if (facts.stabilityRunning) return { code: 'stability-active', message: 'Wait for the active Stability Lab run to finish.' };
  return null;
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
  'TDR/device-removed occurred; recovered by restoring the last verified settings and retesting them.';
export const AUTO_OC_TDR_RECOVERY_PRESWEEP_DETAIL =
  'TDR/device-removed occurred; recovered by restoring the pre-sweep settings and retesting them.';
export const AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL =
  'TDR/device-removed occurred on the baseline pre-sweep settings; the stock/pre-sweep settings are not stable on this GPU, so the sweep is aborting.';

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
export type VramFailureAction = 'pass' | 'step-back' | 'tdr-recovery' | 'fatal' | 'cancelled';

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

/**
 * The bounded escalation ladder for consecutive failures (TDR or soft
 * artifact/health) in one recovery chain:
 *   1st failure -> VRAM one step back (last verified value), 60 s retest;
 *   2nd consecutive -> VRAM one additional step back (or stock floor);
 *   3rd consecutive -> primary axis one step back, VRAM kept reduced.
 * A caller walks the rungs in order, one 60 s window per distinct tuple;
 * a passing 60 s window resets the caller's consecutive-failure count,
 * and exhausting the ladder falls back to the existing restore path.
 * When VRAM is excluded, unavailable, or already at its floor, the
 * ladder steps the primary axis instead (two bounded primary rungs).
 * Floors are never crossed and consecutive duplicates are removed.
 */
export function planEscalationLadder(input: {
  primary: number; primaryFloor: number; primaryStep: number;
  vram: number | null; vramFloor: number | null; vramStep: number;
  vramAvailable: boolean;
}): EscalationRung[] {
  const out: EscalationRung[] = [];
  const push = (primary: number, vram: number | null, rung: EscalationRung['rung']): void => {
    const last = out[out.length - 1];
    if (last && last.primary === primary && last.vram === vram) return;
    out.push({ primary, vram, rung });
  };
  let primary = input.primary;
  let vram = input.vram;
  push(primary, vram, 'top');
  const vramUsable = input.vramAvailable && vram !== null && input.vramFloor !== null && vram > input.vramFloor + 1e-9;
  const stepPrimary = (): boolean => {
    if (!(primary > input.primaryFloor + 1e-9)) return false;
    primary = Math.max(input.primaryFloor, primary - Math.max(1, input.primaryStep));
    return true;
  };
  if (vramUsable) {
    const floor = input.vramFloor as number;
    vram = Math.max(floor, (vram as number) - Math.max(1, input.vramStep));
    push(primary, vram, 'vram-1');
    if (vram > floor + 1e-9) {
      vram = Math.max(floor, vram - Math.max(1, input.vramStep));
      push(primary, vram, 'vram-2');
    }
    if (stepPrimary()) push(primary, vram, 'primary-1');
  } else {
    if (stepPrimary()) push(primary, vram, 'primary-1');
    if (stepPrimary()) push(primary, vram, 'primary-2');
  }
  return out;
}

export function classifyVramFailure(evidence: VramFailureEvidence): VramFailureAction {
  const outcome = String(evidence.outcome ?? '');
  if (outcome === 'cancelled') return 'cancelled';
  if (evidence.sessionStarted === false) return 'fatal';
  const reason = evidence.abortReason ?? null;
  const causes = evidence.causes ?? [];
  const tdr = outcome === 'tdr' || reason === 'tdr' || reason === 'device-removed'
    || (typeof evidence.tdrDelta === 'number' && evidence.tdrDelta > 0)
    || causes.some((cause) => cause.kind === 'tdr');
  if (tdr) return 'tdr-recovery';
  if (outcome === 'passed') return 'pass';
  if (reason !== null && VRAM_STEP_BACK_ABORT_REASONS.includes(reason)) return 'step-back';
  const positive = (value: number | null | undefined): boolean => typeof value === 'number' && value > 0;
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
    'display-baseline': 'the display-driver event baseline could not be read',
    'whea-query': 'the Event Log query failed',
    'display-fault': 'display-driver fault events could not be read',
    identity: 'the GPU identity was unavailable for attribution',
    process: 'the Event Log query process failed',
    parse: 'the Event Log query returned malformed output',
    unsupported: 'this host does not support WHEA monitoring',
    unchecked: 'the hardware-error log was not checked',
    ok: 'hardware-error monitoring was interrupted',
  };
  const reasons: Record<string, string> = {
    'channel-unreadable': 'the System event log could not be read',
    'provider-missing': 'this image has no WHEA provider',
    'access-denied': 'access to the System event log was denied',
    'identity-unavailable': 'the GPU identity was unavailable for attribution',
    'malformed-output': 'the Event Log query returned malformed output',
    'unsupported-host': 'this host does not support WHEA monitoring',
  };
  const message = (reason && reasons[reason]) || messages[stage] || 'hardware-error monitoring was unavailable';
  return 'WHEA / hardware-error log not readable (' + stage + '): ' + message
    + '; corrected-error detection was unavailable.';
}

export interface AutoOcSoakStatus {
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
        + formatRate(rate) + ' of unique traffic in the window, under the '
        + formatRate(floor) + ' floor), so this window is not a validated tuning.'
      : null,
  };
}

/** Classify one completed (or aborted) soak using the Stability Lab data. */
export function classifyAutoOcSoak(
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
    return { outcome: 'unavailable', detail: 'The Stability run is still running; a partial window is not a pass.' };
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
        + '), so this window is not verified.',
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
        ? 'WebView2 ' + renderFault.kind + ' was reported during the stress test (driver-fault);'
          + ' the workload counters alone cannot clear it.'
        : driverFaults > 0
          ? driverFaults + ' Display driver fault(s) during the stress test.'
          : 'A Display driver fault occurred during the stress test.',
    };
  }
  const reason = status.abortReason ?? null;
  const tdr = Number(status.tdrCount ?? 0);
  if (tdr > 0 || reason === 'tdr') {
    return {
      outcome: 'tdr',
      detail: tdr > 0
        ? tdr + ' TDR / device-removed event(s) during the stress test.'
        : 'The run aborted on a GPU hang / TDR.',
    };
  }
  const artifacts = Number(status.artifactErrorCount ?? 0);
  const checks = Number(status.artifactChecks ?? 0);
  if (artifacts > 0 || reason === 'artifact-error') {
    return {
      outcome: 'artifact',
      detail: (artifacts > 0 ? artifacts + ' artifact/readback mismatch(es)' : 'An artifact readback mismatch')
        + (checks > 0 ? ' of ' + checks + ' check(s)' : '') + ' during the stress test.',
    };
  }
  // The status carries the monitor's LIFETIME total; only the delta since the
  // run started is evidence for this stress test (pre-existing records are common).
  const wheaTotal = Number(status.whea?.errorCount ?? 0);
  const wheaBaseline = Number(status.whea?.baselineErrorCount ?? 0);
  const wheaDelta = Number.isFinite(wheaTotal) && Number.isFinite(wheaBaseline)
    ? Math.max(0, wheaTotal - wheaBaseline)
    : 0;
  if (wheaDelta > 0 || reason === 'whea') {
    return {
      outcome: 'whea',
      detail: wheaDelta > 0
        ? wheaDelta + ' new WHEA record(s) during the stress test (monitor total ' + wheaTotal + ').'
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
      detail: 'The stress workload stopped retiring work in this window ('
        + reason + '), so the step is inconclusive; the sweep steps back and continues.',
    };
  }
  if (reason === 'workload-error') {
    return { outcome: 'aborted', detail: 'The stress workload failed (workload-error), so the stress test proved nothing.' };
  }
  if (reason) return { outcome: 'aborted', detail: String(reason) };
  if (status.state === 'aborted') {
    return { outcome: 'aborted', detail: 'The stability run aborted before the stress test completed.' };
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
    return { outcome: 'warning', detail: 'The Stability Lab reported a warning for this window.' };
  }
  const completed = outcome === 'passed' || outcome === 'completed' || outcome === null;
  if (completed && samples > 0 && checks > 0) {
    const rate = typeof windowSeconds === 'number' && Number.isFinite(windowSeconds) && windowSeconds > 0
      ? checks / windowSeconds : null;
    return {
      outcome: 'passed',
      detail: 'No crash, TDR' + (wheaCoverageWarning(status.whea, status.wheaWarning) ? '' : ', WHEA') + ' or threshold breach in the window; no artifact was observed by the stress probe ('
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
