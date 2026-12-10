// Arc Power - stock reset planning for Auto Tuning.
//
// The reset is a safe-direction write: zero core offsets, write the driver
// STOCK VF curve, restore the default PL/VRAM values and stock OC mode. This
// pure planner decides what actually needs a write; the modal performs the
// bounded verify/clear sequence.

export interface RestoreDefaultsLive {
  vfCurveDefault?: unknown;
  gpuFreqOffsetMhz?: number | null;
  gpuVoltOffsetV?: number | null;
  powerLimitW?: number | null;
  vramFreqOffsetGts?: number | null;
}

export interface RestoreDefaultsRanges {
  powerLimitW?: { default?: number | null } | null;
  vramFreqOffsetGts?: { default?: number | null } | null;
}

export interface RestoreDefaultsPlan {
  zeroOffsets: boolean;
  resetCurve: boolean;
  scalars: { powerLimitW?: number; vramFreqOffsetGts?: number };
  mode: 'stock';
  changed: string[];
}

function finite(value: unknown): number | null {
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

/** Like `finite`, but an explicit null/undefined is unreadable, not zero. */
function readable(value: unknown): number | null {
  if (value === null || value === undefined) return null;
  return finite(value);
}

export function buildRestoreDefaultsPlan(
  live: RestoreDefaultsLive | null | undefined,
  ranges: RestoreDefaultsRanges | null | undefined,
): RestoreDefaultsPlan {
  const frequency = finite(live?.gpuFreqOffsetMhz) ?? 0;
  const voltage = finite(live?.gpuVoltOffsetV) ?? 0;
  const zeroOffsets = Math.abs(frequency) > 1e-9 || Math.abs(voltage) > 1e-9;
  const resetCurve = Array.isArray(live?.vfCurveDefault) && live.vfCurveDefault.length >= 2;
  const powerDefault = finite(ranges?.powerLimitW?.default);
  const vramDefault = finite(ranges?.vramFreqOffsetGts?.default);
  const scalars: RestoreDefaultsPlan['scalars'] = {};
  if (powerDefault !== null) scalars.powerLimitW = powerDefault;
  if (vramDefault !== null) scalars.vramFreqOffsetGts = vramDefault;
  const changed: string[] = [];
  if (zeroOffsets) changed.push('core offsets');
  if (resetCurve) changed.push('VF curve');
  if (scalars.powerLimitW !== undefined) changed.push('power limit');
  if (scalars.vramFreqOffsetGts !== undefined) changed.push('VRAM clock');
  changed.push('OC mode');
  return { zeroOffsets, resetCurve, scalars, mode: 'stock', changed };
}

/** Stock facts shared by both Auto Tuning cards. Unreadable values are null. */
export interface TuningStockFacts {
  coreOffsetMhz?: number | null;
  voltOffsetV?: number | null;
  powerLimitW?: number | null;
  powerLimitDefault?: number | null;
  vramFreqOffsetGts?: number | null;
  vramFreqOffsetDefault?: number | null;
  /**
   * Undervolt cards only: true when the live VF curve equals the driver STOCK
   * reference. `null`/`undefined` means the pair was not readable.
   */
  curveReferenceOk?: boolean | null;
}

export type RecoveryKind = 'none' | 'deactivate' | 'reset' | 'both';
export type RecoveryActionKind = Exclude<RecoveryKind, 'none'>;

export interface RecoveryAction {
  kind: RecoveryKind;
  label: string;
  help: string;
  /** Inline confirmation sentence, or null when the action needs no confirm. */
  confirm: string | null;
}

const OFFSET_EPSILON = 1e-9;
const SCALAR_EPSILON = 0.5;

/**
 * Judge ONE card's tuning against stock.
 *
 * Overclock (`curve: false`) checks core offset, voltage offset, power limit
 * and VRAM clock. Undervolt (`curve: true`) adds "live curve equals STOCK
 * reference". A control only counts when every side it needs is readable;
 * unreadable controls are skipped, so an all-skipped read is stock. A GPU can
 * report `ocMode === 'advanced'` while every control is stock, so the mode is
 * deliberately not an input here.
 */
export function tuningIsStock(
  facts: TuningStockFacts | null | undefined,
  options: { curve: boolean },
): boolean {
  if (!facts) return true;
  const controls: boolean[] = [];
  // Offsets have a fixed stock target of zero; one readable side is enough.
  const core = readable(facts.coreOffsetMhz);
  if (core !== null) controls.push(Math.abs(core) <= OFFSET_EPSILON);
  const voltage = readable(facts.voltOffsetV);
  if (voltage !== null) controls.push(Math.abs(voltage) <= OFFSET_EPSILON);
  // PL/VRAM can only be judged when BOTH the live value and the default read.
  const power = readable(facts.powerLimitW);
  const powerDefault = readable(facts.powerLimitDefault);
  if (power !== null && powerDefault !== null) controls.push(Math.abs(power - powerDefault) <= SCALAR_EPSILON);
  const vram = readable(facts.vramFreqOffsetGts);
  const vramDefault = readable(facts.vramFreqOffsetDefault);
  if (vram !== null && vramDefault !== null) controls.push(Math.abs(vram - vramDefault) <= SCALAR_EPSILON);
  // The reference flag already encodes "both live and STOCK are readable".
  if (options.curve && typeof facts.curveReferenceOk === 'boolean') controls.push(facts.curveReferenceOk);
  return controls.every(Boolean);
}

/** The capability surface a reset proof reads (the same shape Reset writes). */
export interface ResetStockRanges {
  ranges?: Record<string, { default?: number | null } | null | undefined> | null;
  /** `caps.controls`: which controls this GPU EXPOSES. A supported control
   *  must be proven; an unsupported one is not required. */
  controls?: Record<string, boolean | undefined> | null;
}

/**
 * POSITIVE stock proof after a Reset to default.
 *
 * `tuningIsStock` is a DASHBOARD verdict: it skips every control it cannot
 * read, so an unreadable surface still reads stock. A reset CLAIM cannot: every
 * control the GPU exposes must be present, finite and at its stock target, and
 * a missing PL/VRAM read-back must never pass (`Math.abs(NaN - default) > 0.5`
 * is false, which used to report an unreadable control as stock).
 */
export function resetStockIsProven(
  state: Record<string, unknown> | null | undefined,
  caps: ResetStockRanges | null | undefined,
  options: { curve: boolean },
): boolean {
  if (!state) return false;
  const supported = (control: string): boolean => caps?.controls?.[control] === true;
  // Offsets: stock is a fixed zero, so one readable side is enough - but a
  // SUPPORTED offset that cannot be read is unproven, not stock.
  for (const [key, control] of [
    ['gpuFreqOffsetMhz', 'gpuFreqOffset'],
    ['gpuVoltOffsetV', 'gpuVoltOffset'],
  ] as const) {
    if (!supported(control) && !caps?.ranges?.[key]) continue;
    const live = readable(state[key]);
    if (live === null || Math.abs(live) > OFFSET_EPSILON) return false;
  }
  // A SUPPORTED scalar needs BOTH a finite default and a finite read-back: a
  // missing range for a supported control used to be skipped entirely, and a
  // missing read-back used to pass `Math.abs(NaN - default) > 0.5`.
  for (const [key, control] of [
    ['powerLimitW', 'powerLimit'],
    ['vramFreqOffsetGts', 'vramFreqOffset'],
  ] as const) {
    const range = caps?.ranges?.[key];
    if (!supported(control) && !range) continue;
    const fallback = readable(range?.default);
    const live = readable(state[key]);
    if (fallback === null || live === null) return false;
    if (Math.abs(live - fallback) > SCALAR_EPSILON) return false;
  }
  // A supported GPU lock must READ BACK UNLOCKED: an ACTIVE 0.9 V / 2000 MHz
  // lock is a pinned tuning, not stock, and the pair lives outside the ranges.
  // `null` is the driver's own "no lock" read (unlocked); a pair must be {0,0}.
  const lock = state.gpuLock as { voltageV?: unknown; freqMhz?: unknown } | null | undefined;
  if (lock !== null && lock !== undefined) {
    if (typeof lock !== 'object') return false;
    const voltage = readable(lock.voltageV) ?? Number.NaN;
    const freq = readable(lock.freqMhz) ?? Number.NaN;
    if (!Number.isFinite(voltage) || !Number.isFinite(freq)) return false;
    if (Math.abs(voltage) > OFFSET_EPSILON || Math.abs(freq) > OFFSET_EPSILON) return false;
  }
  if (options.curve) {
    const stock = state.vfCurveDefault;
    const live = state.vfCurve;
    if (!Array.isArray(stock) || !Array.isArray(live) || stock.length < 2 || stock.length !== live.length) return false;
    for (let index = 0; index < stock.length; index += 1) {
      if (Number((stock[index] as { freqMhz?: number })?.freqMhz)
        !== Number((live[index] as { freqMhz?: number })?.freqMhz)) return false;
    }
  }
  return true;
}

/** One copy source for the recovery card on both Auto Tuning cards. */
export const RECOVERY_COPY: Record<RecoveryActionKind, Omit<RecoveryAction, 'kind'>> = {
  deactivate: {
    label: 'Deactivate Profile',
    help: 'Clears the active profile on this GPU. The saved profile is kept.',
    confirm: null,
  },
  reset: {
    label: 'Reset to default Settings',
    help: 'Restores stock tuning on this GPU.',
    confirm: 'This resets tuning to defaults on this GPU.',
  },
  both: {
    label: 'Deactivate Profile & Revert Settings',
    help: 'Clears the active profile, then restores stock tuning on this GPU. The saved profile is kept.',
    confirm: 'This clears the active profile and resets tuning to defaults.',
  },
};

export const RECOVERY_CONFIRM_LABEL: Record<RecoveryActionKind, string> = {
  deactivate: 'Deactivate',
  reset: 'Reset',
  both: 'Deactivate & Revert',
};

export const RECOVERY_BUSY_LABEL: Record<RecoveryActionKind, string> = {
  deactivate: 'Deactivating…',
  reset: 'Resetting…',
  both: 'Reverting…',
};

/**
 * The card's decision table:
 * - active + stock      -> Deactivate Profile (no confirm)
 * - non-stock + no active -> Reset to default Settings (inline confirm)
 * - active + non-stock  -> merged Deactivate Profile & Revert Settings
 * - stock + no active   -> nothing; the Tuning page owns its global reset
 */
export function autoTuningRecoveryAction(facts: { active: boolean; stock: boolean }): RecoveryAction {
  const kind: RecoveryKind = facts.active
    ? (facts.stock ? 'deactivate' : 'both')
    : (facts.stock ? 'none' : 'reset');
  if (kind === 'none') return { kind, label: '', help: '', confirm: null };
  return { kind, ...RECOVERY_COPY[kind] };
}
