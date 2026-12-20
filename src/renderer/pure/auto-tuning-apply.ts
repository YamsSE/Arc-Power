// Arc Power - Apply Auto Tune comparison (pure, DOM-free).
//
// Turns an Auto OC (core) or Auto UV (vf) result into the comparison rows the
// apply modal shows, plus the one-tuner-step-back "safe" target. It imports
// only pure modules - never the runners, the modal or any DOM module - and it
// is deterministic: two calls on the same frozen input return deep-equal output.
//
// Documented defaults (where the contract leaves a detail open):
// - OC stock core/voltage cells format the provided baseline (0 in a normal
//   run) instead of hard-coding 0, so a missing baseline is "unavailable".
// - Only the VRAM/core controls can step; PL and voltage are copied unchanged,
//   so they never make a safe target available on their own.
// - The UV step defaults to 1 MHz when steps.vramMhz is missing (the contract
//   says max(1, steps.vramMhz), with no AUTO_OC fallback constant).
// - safeTarget is null whenever safeAvailable is false (never apply a refused
//   or no-op target); rows still show the computed safe values.
// - A missing vramFloorMhz means no floor: the step is taken as-is.
// - applicable is true on every emitted row because the rows array is already
//   filtered to the rows that are part of the result.
// - exactNotes stays empty: the exact side has no clamps to explain; it is kept
//   for contract symmetry with safeNotes.
// - units.voltage is accepted but not rendered: the OC voltage row prints the
//   baseline/offset mV the runner reports (no raw->display conversion applies).
//   powerLimitStockW is carried into the UV comparison input but no UV power
//   row is emitted, so it reaches only the exact target.
// - The UV VF row renders the voltage change in the user-facing sign (negative
//   = undervolt), like the UV step table and the result copy. The runner's
//   voltageDeltaMv is the reduction MAGNITUDE (positive = below stock), so the
//   row negates it; the raw target fields keep the runner's sign.

import { AUTO_OC_STEP_MHZ, AUTO_OC_VRAM_STEP_MHZ } from './auto-oc.ts';
import type { AutoOcUnitConversion } from './auto-oc.ts';
import type { VfCurvePoint } from './vf-curve.ts';
import { vfDerivedVoltageDeltaMv } from './vf-voltage.ts';

export interface TuningTarget {
  coreOffsetMhz: number | null;
  /**
   * Voltage offset in mV as the runner reports it. Overclock: the signed
   * offset written to the GPU (+30 = raised). Undervolt: the derived curve
   * delta at the reference clock - the runner's REDUCTION magnitude, whose
   * sign convention is not the row's: compareUvResult renders the VF row as
   * -delta (a reduction reads negative), while this field keeps the magnitude
   * the runner (and every apply/claim path) uses.
   */
  voltOffsetMv: number | null;
  powerLimitW: number | null;
  vramMhz: number | null;
  vfCurve: VfCurvePoint[] | null;
}

export interface TuningComparisonRow {
  id: 'core' | 'voltage' | 'power' | 'vram' | 'vf';
  label: string;
  stock: string;
  exact: string;
  safe: string;
  safeUnchanged: boolean;
  applicable: boolean;
}

export interface TuningComparison {
  mode: 'core' | 'vf';
  rows: TuningComparisonRow[];
  exactTarget: TuningTarget;
  safeTarget: TuningTarget | null;
  safeAvailable: boolean;
  safeDisabledReason: string | null;
  safeNotes: string[];
  exactNotes: string[];
  /** Proven identity of a VF safer curve, relative to the run snapshot. */
  safeCurveOrigin?: 'stock' | 'before-test';
}

export interface OcComparisonInput {
  units: { pl: AutoOcUnitConversion; voltage: AutoOcUnitConversion; vram: AutoOcUnitConversion };
  stock: { coreOffsetMhz: number | null; voltOffsetMv: number | null; powerLimitW: number | null; vramMhz: number | null };
  exact: { coreOffsetMhz: number; voltOffsetMv: number | null; powerLimitW: number | null; vramMhz: number | null; vramIncluded: boolean };
  steps: { coreMhz: number | null; vramMhz: number | null };
  vramFloorMhz: number | null;
  voltageFloorV: number;
}

export interface UvComparisonInput {
  units: { vram: AutoOcUnitConversion };
  stock: { vramMhz: number | null; vfCurve: VfCurvePoint[] | null };
  exact: {
    vfCurve: VfCurvePoint[];
    vfTopMhz: number;
    voltageDeltaMv: number | null;
    vramMhz: number | null;
    vramIncluded: boolean;
    vramTracked: boolean;
    powerLimitW: number | null;
    powerLimitStockW: number | null;
  };
  stepBackCurve: VfCurvePoint[] | null;
  steps: { vramMhz: number | null };
  vramFloorMhz: number | null;
  referenceMhz: number | null;
  voltageFloorV: number;
}

const UNAVAILABLE = 'unavailable';
const SAME = 'Same';
const ALREADY_SAFEST = 'Already at the safest step.';
const NO_SAFE_CURVE = 'No safer VF curve is available.';
const NOT_RETESTED = 'Not re-tested.';
const VRAM_UNTRACKED = 'VRAM could not be tuned on this host.';

function finite(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** Round display noise and drop negative zero, keeping ASCII signs only. */
function tidy(value: number): number {
  const rounded = Math.round(value * 1000) / 1000;
  return Object.is(rounded, -0) ? 0 : rounded;
}

export function formatSignedMhz(value: number | null): string {
  const v = finite(value);
  if (v === null) return UNAVAILABLE;
  const n = tidy(v);
  return (n > 0 ? '+' : '') + n + ' MHz';
}

export function formatSignedMv(value: number | null): string {
  const v = finite(value);
  if (v === null) return UNAVAILABLE;
  const n = tidy(v);
  return (n > 0 ? '+' : '') + n + ' mV';
}

export function formatWatts(value: number | null): string {
  const v = finite(value);
  if (v === null) return UNAVAILABLE;
  return tidy(v) + ' W';
}

export function formatVramMhz(value: number | null): string {
  const v = finite(value);
  if (v === null) return UNAVAILABLE;
  return tidy(v) + ' MHz';
}

export function formatVfPoint(topMhz: number | null, deltaMv: number | null): string {
  const top = finite(topMhz);
  const delta = finite(deltaMv);
  if (top === null || delta === null) return UNAVAILABLE;
  return tidy(top) + ' MHz \u00b7 ' + formatSignedMv(delta);
}

function display(units: AutoOcUnitConversion, raw: number | null): number | null {
  const value = finite(raw);
  if (value === null) return null;
  const shown = units.toDisplay(value);
  return Number.isFinite(shown) ? shown : null;
}

function cloneCurve(curve: VfCurvePoint[] | null): VfCurvePoint[] | null {
  return curve ? curve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz })) : null;
}

function curveTopMhz(curve: VfCurvePoint[] | null): number | null {
  if (!curve || curve.length === 0) return null;
  return finite(curve[curve.length - 1]?.freqMhz);
}

export function sameCurve(a: VfCurvePoint[] | null, b: VfCurvePoint[] | null): boolean {
  if (!a || !b) return a === b;
  return a.length === b.length
    && a.every((point, index) => point.voltageV === b[index].voltageV && point.freqMhz === b[index].freqMhz);
}

function vramFloorNote(floor: number): string {
  return 'VRAM limited to the pre-run ' + tidy(floor) + ' MHz.';
}

function floorRefusal(voltageFloorV: number): string {
  // The floor is a negative voltage: show it signed, as the user sees it.
  return 'The safer step is outside the ' + Math.round(voltageFloorV * 1000) + ' mV product floor.';
}

/** One driver step (or the documented fallback) decides "already equal". */
export function withinControlStep(
  current: number,
  wanted: number,
  key: string,
  capabilities: { ranges?: Record<string, { step?: number } | undefined> } | null,
): boolean {
  if (!Number.isFinite(current) || !Number.isFinite(wanted)) return false;
  const step = Math.abs(Number(capabilities?.ranges?.[key]?.step ?? 0));
  const fallback = key === 'gpuFreqOffsetMhz' || key === 'vramFreqOffsetGts' ? 0 : key === 'powerLimitW' ? 0.5 : 0.0005;
  const tolerance = Math.max(step > 0 ? step / 2 : fallback, 1e-6);
  return Math.abs(current - wanted) <= tolerance;
}

/** The AutoOcProfile the modal's result summary paints. */
export interface AppliedTuningProfile {
  gpuFreqOffsetMhz: number;
  gpuVoltOffsetV?: number;
  powerLimitW?: number;
  vramFreqOffsetGts?: number;
  fanMode: 'auto';
}

/**
 * The profile an applied target leaves live, in AutoOcProfile DISPLAY units
 * (the same units the runner's profile carries and the paint path renders -
 * mV from volts * 1000, W, MHz). Never convert through the capability units
 * here: those are for the RAW settings payload saveTargetProfile writes.
 */
export function appliedTuningProfile(target: TuningTarget): AppliedTuningProfile {
  return {
    gpuFreqOffsetMhz: target.coreOffsetMhz ?? 0,
    ...(target.voltOffsetMv === null ? {} : { gpuVoltOffsetV: target.voltOffsetMv / 1000 }),
    ...(target.powerLimitW === null ? {} : { powerLimitW: target.powerLimitW }),
    ...(target.vramMhz === null ? {} : { vramFreqOffsetGts: target.vramMhz }),
    fanMode: 'auto',
  };
}

export interface TargetWritePlanInput {
  /** The live settings row, keyed by canonical setting name. */
  live: Record<string, unknown>;
  target: TuningTarget;
  units: { pl: AutoOcUnitConversion; voltage: AutoOcUnitConversion; vram: AutoOcUnitConversion };
  capabilities: { ranges?: Record<string, { step?: number } | undefined> } | null;
}

export interface TargetWritePlan {
  /** Settings that differ from the live row and must be written. */
  patch: Record<string, number>;
  /** Settings the live row already matches (nothing written). */
  unchanged: string[];
}

/**
 * Which controls a target must write, decided ONCE for the exact and the safe
 * target. Core and VRAM are the stepped controls (the safe target lowers
 * them); power limit and voltage are copied unchanged into the safe target, so
 * they are still written whenever the live row differs - a retry after a
 * baseline restore must never activate a profile that claims values the GPU
 * is not actually running.
 */
export function targetWritePlan(input: TargetWritePlanInput): TargetWritePlan {
  const patch: Record<string, number> = {};
  const unchanged: string[] = [];
  const put = (key: string, value: number | null): void => {
    if (value === null || !Number.isFinite(value)) return;
    const current = input.live[key];
    const differs = typeof current !== 'number' || !Number.isFinite(current)
      || !withinControlStep(current, value, key, input.capabilities);
    if (differs) patch[key] = value;
    else unchanged.push(key);
  };
  put('gpuFreqOffsetMhz', input.target.coreOffsetMhz);
  put('gpuVoltOffsetV', input.target.voltOffsetMv === null ? null : input.units.voltage.toRaw(input.target.voltOffsetMv / 1000));
  put('powerLimitW', input.target.powerLimitW === null ? null : input.units.pl.toRaw(input.target.powerLimitW));
  put('vramFreqOffsetGts', input.target.vramMhz === null ? null : input.units.vram.toRaw(input.target.vramMhz));
  return { patch, unchanged };
}

/**
 * Clear a committed run's recovery journal, retrying once like the runners.
 *
 * A retained journal makes the next boot restore the pre-run tuple, so a
 * caller must never report a clean success when this returns false.
 */
export async function clearJournalWithRetry(clear: () => Promise<unknown>): Promise<boolean> {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      await clear();
      return true;
    } catch { /* retry once, then report the retained journal */ }
  }
  return false;
}

export function compareOcResult(input: OcComparisonInput): TuningComparison {
  const { exact, stock } = input;
  const safeNotes: string[] = [];
  const exactNotes: string[] = [];

  const coreStep = Math.max(1, input.steps.coreMhz || AUTO_OC_STEP_MHZ);
  const exactCore = finite(exact.coreOffsetMhz);
  let safeCore: number | null = null;
  if (exactCore !== null) {
    const candidate = exactCore - coreStep;
    safeCore = Math.max(0, candidate);
    // Only a clamp that actually changed the value is worth a note: at an
    // exact 0 MHz the safe step is unchanged, not "limited to stock".
    if (safeCore !== candidate && safeCore !== exactCore) safeNotes.push('Core limited to stock (0 MHz).');
  }

  const vramStep = Math.max(1, input.steps.vramMhz || AUTO_OC_VRAM_STEP_MHZ);
  const exactVram = exact.vramIncluded ? finite(exact.vramMhz) : null;
  const vramFloor = finite(input.vramFloorMhz);
  let safeVram: number | null = null;
  if (exactVram !== null) {
    const candidate = exactVram - vramStep;
    safeVram = vramFloor === null ? candidate : Math.max(vramFloor, candidate);
    if (vramFloor !== null && safeVram !== candidate) safeNotes.push(vramFloorNote(vramFloor));
  }

  const coreChanged = exactCore !== null && safeCore !== null && safeCore !== exactCore;
  const vramChanged = exactVram !== null && safeVram !== null && safeVram !== exactVram;
  let safeAvailable = true;
  let safeDisabledReason: string | null = null;
  if (!coreChanged && !vramChanged) {
    safeAvailable = false;
    safeDisabledReason = ALREADY_SAFEST;
  }

  const exactTarget: TuningTarget = {
    coreOffsetMhz: exactCore,
    voltOffsetMv: finite(exact.voltOffsetMv),
    powerLimitW: finite(exact.powerLimitW),
    vramMhz: exact.vramIncluded ? exactVram : null,
    vfCurve: null,
  };
  const safeTarget: TuningTarget | null = safeAvailable
    ? {
      coreOffsetMhz: safeCore,
      voltOffsetMv: finite(exact.voltOffsetMv),
      powerLimitW: finite(exact.powerLimitW),
      vramMhz: exact.vramIncluded ? safeVram : null,
      vfCurve: null,
    }
    : null;

  const rows: TuningComparisonRow[] = [];
  const coreUnchanged = exactCore !== null && safeCore === exactCore;
  rows.push({
    id: 'core',
    label: 'Core offset',
    stock: formatSignedMhz(finite(stock.coreOffsetMhz)),
    exact: formatSignedMhz(exactCore),
    safe: coreUnchanged ? SAME : formatSignedMhz(safeCore),
    safeUnchanged: coreUnchanged,
    applicable: true,
  });

  const exactVolt = finite(exact.voltOffsetMv);
  if (exactVolt !== null) {
    rows.push({
      id: 'voltage',
      label: 'Voltage offset',
      stock: formatSignedMv(finite(stock.voltOffsetMv)),
      exact: formatSignedMv(exactVolt),
      safe: SAME,
      safeUnchanged: true,
      applicable: true,
    });
  }

  const exactPower = finite(exact.powerLimitW);
  if (exactPower !== null) {
    rows.push({
      id: 'power',
      label: 'Power limit',
      stock: formatWatts(display(input.units.pl, stock.powerLimitW)),
      exact: formatWatts(exactPower),
      safe: SAME,
      safeUnchanged: true,
      applicable: true,
    });
  }

  if (exactVram !== null) {
    const vramUnchanged = safeVram !== null && safeVram === exactVram;
    rows.push({
      id: 'vram',
      label: 'VRAM clock',
      stock: formatVramMhz(display(input.units.vram, stock.vramMhz)),
      exact: formatVramMhz(exactVram),
      safe: vramUnchanged ? SAME : formatVramMhz(safeVram),
      safeUnchanged: vramUnchanged,
      applicable: true,
    });
  }

  return {
    mode: 'core',
    rows,
    exactTarget,
    safeTarget,
    safeAvailable,
    safeDisabledReason,
    safeNotes,
    exactNotes,
  };
}

export function compareUvResult(input: UvComparisonInput): TuningComparison {
  const { exact, stock } = input;
  const safeNotes: string[] = [];
  const exactNotes: string[] = [];

  const safeCurve = cloneCurve(input.stepBackCurve ?? stock.vfCurve);

  const vramStep = Math.max(1, finite(input.steps.vramMhz) ?? 0);
  const exactVram = finite(exact.vramMhz);
  const vramFloor = finite(input.vramFloorMhz);
  let safeVram: number | null = null;
  if (exact.vramIncluded && exact.vramTracked && exactVram !== null) {
    const candidate = exactVram - vramStep;
    safeVram = vramFloor === null ? candidate : Math.max(vramFloor, candidate);
    if (vramFloor !== null && safeVram !== candidate) safeNotes.push(vramFloorNote(vramFloor));
  }
  if (exact.vramIncluded && !exact.vramTracked) safeNotes.push(VRAM_UNTRACKED);

  const reference = finite(input.referenceMhz);
  const safeTopMhz = curveTopMhz(safeCurve);
  const safeDelta = stock.vfCurve && safeCurve && reference !== null
    ? vfDerivedVoltageDeltaMv(stock.vfCurve, safeCurve, reference)
    : null;

  let safeAvailable = true;
  let safeDisabledReason: string | null = null;
  if (safeCurve === null) {
    safeAvailable = false;
    safeDisabledReason = NO_SAFE_CURVE;
  } else {
    const floorMv = finite(input.voltageFloorV) === null ? null : Math.abs(input.voltageFloorV * 1000);
    if (safeDelta !== null && floorMv !== null && Math.abs(safeDelta) > floorMv) {
      safeAvailable = false;
      safeDisabledReason = floorRefusal(Number(input.voltageFloorV));
    } else {
      const curveChanged = !sameCurve(safeCurve, exact.vfCurve);
      const vramChanged = exact.vramIncluded && exact.vramTracked
        && exactVram !== null && safeVram !== null && safeVram !== exactVram;
      if (!curveChanged && !vramChanged) {
        safeAvailable = false;
        safeDisabledReason = ALREADY_SAFEST;
      }
    }
  }
  safeNotes.push(NOT_RETESTED);

  const exactTarget: TuningTarget = {
    coreOffsetMhz: null,
    voltOffsetMv: finite(exact.voltageDeltaMv),
    powerLimitW: finite(exact.powerLimitW),
    vramMhz: exact.vramIncluded ? exactVram : null,
    vfCurve: cloneCurve(exact.vfCurve),
  };
  const safeTarget: TuningTarget | null = safeAvailable
    ? {
      coreOffsetMhz: null,
      voltOffsetMv: safeDelta,
      powerLimitW: finite(exact.powerLimitW),
      vramMhz: exact.vramIncluded && exact.vramTracked ? safeVram : null,
      vfCurve: cloneCurve(safeCurve),
    }
    : null;

  const rows: TuningComparisonRow[] = [];
  const vfUnchanged = safeCurve !== null && sameCurve(safeCurve, exact.vfCurve);
  // voltageDeltaMv is the reduction magnitude (positive = below stock) while
  // every user-facing Undervolt surface shows it as a negative offset. Render
  // the user-facing sign here; 0 stays a plain 0. The stock row is always the
  // stock curve against itself, so its delta is a literal 0.
  const exactDeltaMv = finite(exact.voltageDeltaMv);
  rows.push({
    id: 'vf',
    label: 'VF curve',
    stock: formatVfPoint(curveTopMhz(stock.vfCurve), 0),
    exact: formatVfPoint(finite(exact.vfTopMhz), exactDeltaMv === null ? null : -exactDeltaMv),
    safe: vfUnchanged ? SAME : formatVfPoint(safeTopMhz, safeDelta === null ? null : -safeDelta),
    safeUnchanged: vfUnchanged,
    applicable: true,
  });

  if (exact.vramIncluded) {
    const untracked = !exact.vramTracked;
    const exactDisplay = untracked ? display(input.units.vram, stock.vramMhz) : exactVram;
    const vramUnchanged = untracked || (safeVram !== null && exactDisplay !== null && safeVram === exactDisplay);
    rows.push({
      id: 'vram',
      label: 'VRAM clock',
      stock: formatVramMhz(display(input.units.vram, stock.vramMhz)),
      exact: formatVramMhz(exactDisplay),
      safe: vramUnchanged ? SAME : formatVramMhz(safeVram),
      safeUnchanged: vramUnchanged,
      applicable: true,
    });
  }

  return {
    mode: 'vf',
    rows,
    exactTarget,
    safeTarget,
    safeAvailable,
    safeDisabledReason,
    safeNotes,
    exactNotes,
  };
}
