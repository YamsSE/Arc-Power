// Arc Power - curve-based VF Undervolt planning (pure, DOM-free).
//
// Undervolt walks the anchor rung downward: k*, k*−1, ... Each candidate lifts
// the candidate rung and every rung above it to the NEXT stock frequency, so
// the same sustained clock is asked from lower-voltage rungs. The walk is
// bounded by the voltage reduction (the Auto Tuning target), the rung floor and a hard
// candidate cap. There is no scalar voltage offset and no OC ladder/bisection
// in this mode.

import type { VfCurvePoint } from './vf-curve.ts';
import { vfUndervoltCandidates, type VfUndervoltCandidate } from './vf-voltage.ts';

/** Fast candidate window and final validation timings. */
export const VF_UNDERVOLT_SETTLE_SEC = 3;
/**
 * The candidate window. It must be at least the host's own minimum run length
 * (STABILITY_DURATION_MIN_SEC = 10 s, see stability_contract.rs): a shorter
 * window closes before the native run can reach its terminal status and before
 * the first render-integrity check is recorded, which made every UV window
 * report "no sample/artifact proof".
 *
 * 24 s is the evidence window, not a longer soak: one window has to cover the
 * settle of the newly applied curve, at least one full probe readback (the
 * native gap bound is 1500 ms) and enough samples for a throughput verdict
 * (AUTO_OC_STRESS_MIN_WINDOW_MS = 3 s of real traffic). 12 s left the walk
 * deciding on a single probe and on a few seconds of the tuned region.
 */
export const VF_UNDERVOLT_WINDOW_SEC = 24;
/**
 * The VRAM stage's own evidence window (and the length of its coverage
 * retest): exactly 12 s.
 *
 * A VRAM rung is a screen, not the proof: the kept tuple still has to hold the
 * one 60 s final validation, which keeps the full probe-cycle requirement. A
 * short rung keeps the ladder moving, and a probe shortfall in it is advisory
 * (see the runner's coverage verdict) rather than a failure that demotes or
 * steps the ladder back.
 */
export const VF_UNDERVOLT_VRAM_WINDOW_SEC = 12;
/**
 * Extra polling after the window's own deadline, so a native terminal status
 * (completed/aborted) that lands just past the deadline is still observed and
 * preferred over a stale "running" sample.
 */
export const VF_UNDERVOLT_TERMINAL_GRACE_MS = 2500;
export { AUTO_OC_FINAL_VALIDATION_SEC as VF_UNDERVOLT_VALIDATION_SEC } from './auto-oc.ts';
import { AUTO_OC_FINAL_VALIDATION_SEC as VF_UNDERVOLT_VALIDATION_SEC } from './auto-oc.ts';
/** Stop adding candidates once this much voltage has been removed. */
export const AUTO_UV_TARGETS_MV = [20, 40, 60] as const;
export const VF_UNDERVOLT_TARGET_MV = AUTO_UV_TARGETS_MV[AUTO_UV_TARGETS_MV.length - 1];
/** Hard cap so a pathological curve cannot run forever. */
export const VF_UNDERVOLT_MAX_CANDIDATES = AUTO_UV_TARGETS_MV.length;
export const VF_UNDERVOLT_BASELINE_ROWS = 1;
/**
 * Render-integrity probes per submission on the Undervolt session.
 *
 * One, exactly like the Auto-OC VRAM stage. The native readback is already
 * bounded to PROBE_MAX_GAP_MS = 1500 ms, so a tighter countdown costs no extra
 * reads on a fast workload and guarantees a check inside a SLOW one: the
 * 8-submission default could outlast a whole 24 s candidate window on a
 * throttled workload, and a window with no check at all is not evidence.
 */
export const VF_UNDERVOLT_PROBE_INTERVAL = 1;
/** Reporting threshold for peak shortfall; never a pass/fail criterion. */
export const VF_UNDERVOLT_REACH_TOLERANCE_MHZ = 50;
/** The host refuses a Stability run longer than this (its own session cap). */
export const VF_UNDERVOLT_SESSION_MAX_SEC = 900;
/**
 * Same-tuple retests one run may spend (candidate, VRAM step and validation
 * share this allowance).
 *
 * The rule is "one retest before a coverage-only rejection", but the allowance
 * is what makes the worst case PROVABLE: with the candidate ladder and five VRAM
 * steps, one retest per row plus the step-back chain and the validation tuples
 * cannot fit the host's 900 s cap (it needs ~1080 s) and the session would end
 * mid-row. Two retests keep the whole plan below the cap, and the runner refuses
 * to start past this allowance instead of silently overflowing the session.
 */
export const VF_UNDERVOLT_MAX_RETESTS = 2;

export type VfUndervoltRowKind = 'baseline' | 'candidate' | 'vram' | 'validation';

export interface VfUndervoltRow {
  id: string;
  kind: VfUndervoltRowKind;
  offset: number | null;
  /** Display MHz for a VRAM step row; null for every other kind. */
  vramMhz: number | null;
  /**
   * The applied in-curve voltage delta for a combined validation row. The plan
   * cannot know it before the walk; the runner writes the accepted value onto
   * the live row, and a replay may supply it up front.
   */
  voltageDeltaMv: number | null;
  seconds: number;
  label: string;
}

/** The final combined tuple, when the caller already knows it (a replay or a
 *  preview). The live runner fills the same fields once the tuple is applied. */
export interface VfUndervoltFinalTuple {
  vramMhz?: number | null;
  voltageDeltaMv?: number | null;
}

/** Only rows that actually run in Undervolt mode. */
export function buildVfUndervoltPlan(
  candidateCount = VF_UNDERVOLT_MAX_CANDIDATES,
  vramSteps: readonly number[] = [],
  final?: VfUndervoltFinalTuple,
): VfUndervoltRow[] {
  const rows: VfUndervoltRow[] = [];
  for (let index = 0; index < VF_UNDERVOLT_BASELINE_ROWS; index += 1) {
    rows.push({ id: 'baseline-' + (index + 1), kind: 'baseline', offset: null,
      vramMhz: null, voltageDeltaMv: null, seconds: VF_UNDERVOLT_WINDOW_SEC,
      label: 'Baseline ' + (index + 1) });
  }
  const count = Math.max(1, Math.min(AUTO_UV_TARGETS_MV.length, Math.floor(candidateCount)));
  for (let index = 0; index < count; index += 1) {
    rows.push({ id: 'uv-' + index, kind: 'candidate', offset: -index,
      vramMhz: null, voltageDeltaMv: null, seconds: VF_UNDERVOLT_WINDOW_SEC,
      label: 'UV −' + AUTO_UV_TARGETS_MV[index] + ' mV' });
  }
  for (const value of vramSteps) {
    rows.push({ id: 'vram-' + value, kind: 'vram', offset: null,
      vramMhz: value, voltageDeltaMv: null, seconds: VF_UNDERVOLT_VRAM_WINDOW_SEC,
      label: 'VRAM ' + Math.round(value) + ' MHz' });
  }
  rows.push({ id: 'validation', kind: 'validation', offset: null,
    vramMhz: final?.vramMhz ?? null, voltageDeltaMv: final?.voltageDeltaMv ?? null,
    seconds: VF_UNDERVOLT_VALIDATION_SEC, label: 'Validation 60 s' });
  return rows;
}

export function vfUndervoltCandidatesFor(
  stock: readonly VfCurvePoint[],
  anchor: number,
  range?: { freqMinMhz: number; freqMaxMhz: number } | null,
  referenceMhz?: number | null,
): VfUndervoltCandidate[] {
  return vfUndervoltCandidates(stock, anchor, VF_UNDERVOLT_MAX_CANDIDATES, range, referenceMhz, 10, AUTO_UV_TARGETS_MV);
}

/**
 * The REQUESTED lift point: the frequency the candidate payload asks of the rung
 * the window operates at (the anchor rung's lift ceiling, capped by the next
 * stock rung).
 *
 * It is read from the REQUESTED curve, never from the applied read-back: a
 * driver that normalizes the curve downward must not lower the bar it has to
 * clear. It is NOT the reach target on its own - a requested frequency can sit
 * above the card's achievable boost ceiling (see vfUndervoltReachTargetMhz).
 */
export function vfUndervoltReachMhz(
  curve: readonly VfCurvePoint[] | null | undefined,
  anchor: number,
): number | null {
  if (!Array.isArray(curve) || curve.length === 0) return null;
  const index = Math.max(0, Math.min(Math.floor(anchor), curve.length - 1));
  const value = Number(curve[index]?.freqMhz);
  return Number.isFinite(value) ? value : null;
}

/**
 * The ACHIEVABLE reach target for an Undervolt window.
 *
 * An undervolt is validated by HOLDING the clock the card actually reaches, not
 * by hitting a theoretical curve point above its power/thermal ceiling. The
 * baseline window's observed PEAK (the best boost the card managed at stock on
 * this workload) is that ceiling, so the target is the LOWER of the requested
 * lift point and the achievable peak:
 *
 *   reach = min(requestedRungMhz, baselinePeakMhz)
 *
 * - requested ABOVE the peak (the reported bug: 2970 requested on a 2850-peak
 *   card) -> the peak is the bar, so a window that holds ~2900 is validated.
 * - requested BELOW the peak (a shallow candidate) -> the requested lift is
 *   a reference for reporting, not a pass/fail bar.
 * - no usable baseline peak -> null; the runner reports it as unavailable rather
 *   than fabricating a pass.
 */
export function vfUndervoltReachTargetMhz(
  requestedRungMhz: number | null | undefined,
  baselinePeakMhz: number | null | undefined,
): number | null {
  const requested = typeof requestedRungMhz === 'number' && Number.isFinite(requestedRungMhz)
    && requestedRungMhz > 0 ? requestedRungMhz : null;
  const baseline = typeof baselinePeakMhz === 'number' && Number.isFinite(baselinePeakMhz)
    && baselinePeakMhz > 0 ? baselinePeakMhz : null;
  // No achievable evidence means no achievable target: the caller must say
  // unavailable instead of falling back to the theoretical lift point.
  if (baseline === null) return null;
  if (requested === null) return baseline;
  return Math.min(requested, baseline);
}

/**
 * Session budget for ONE session: the baseline windows (first + noise retry),
 * the candidate ladder, the VRAM steps, the shared same-tuple retest allowance,
 * the three-window step-back chain and up to three 60 s validations (top tuple
 * plus two distinct step-down tuples), plus margin.
 *
 * The budget is ASSERTED, never truncated: the host refuses a run longer than
 * VF_UNDERVOLT_SESSION_MAX_SEC, and silently clamping would end the session in
 * the middle of a window so every later row would read as "no sample".
 */
export function vfUndervoltSessionSeconds(
  candidateCount = VF_UNDERVOLT_MAX_CANDIDATES,
  vramStepCount = 0,
): number {
  const count = Math.max(1, Math.floor(candidateCount));
  const vram = Math.max(0, Math.floor(vramStepCount));
  // The +4 s per applied window is the apply/restore margin. It also absorbs
  // the VF_UNDERVOLT_TERMINAL_GRACE_MS a window may poll past its own deadline,
  // so this one session still covers every window in the walk.
  //
  // TWO baseline windows, not three: the slow-window retry cancels the dead
  // session and budgets its own window in the fresh one, so one session only
  // ever runs baseline 1 plus the noise retry.
  const baselineWindows = 2 * (VF_UNDERVOLT_WINDOW_SEC + 4);
  const appliedWindow = VF_UNDERVOLT_SETTLE_SEC + VF_UNDERVOLT_WINDOW_SEC + 4;
  // A VRAM rung is the shorter screen window, so its apply margin is smaller
  // than a curve candidate's.
  const vramAppliedWindow = VF_UNDERVOLT_SETTLE_SEC + VF_UNDERVOLT_VRAM_WINDOW_SEC + 4;
  // The shared same-tuple retest allowance (candidate/VRAM/validation) plus the
  // step-back chain of up to three 60 s windows.
  const retests = VF_UNDERVOLT_MAX_RETESTS * VF_UNDERVOLT_VALIDATION_SEC;
  const stepBackChain = 3 * VF_UNDERVOLT_VALIDATION_SEC;
  const validations = 3 * VF_UNDERVOLT_VALIDATION_SEC;
  const seconds = baselineWindows
    + count * appliedWindow
    + vram * vramAppliedWindow
    + retests
    + stepBackChain
    + validations
    + 30;
  if (seconds > VF_UNDERVOLT_SESSION_MAX_SEC) {
    throw new Error('The Undervolt session budget (' + seconds + ' s) exceeds the host cap of '
      + VF_UNDERVOLT_SESSION_MAX_SEC + ' s; re-derive the plan instead of truncating the session.');
  }
  return seconds;
}

export const VF_UNDERVOLT_CURVE_SPREAD_MIN_MHZ = 500;
export const VF_UNDERVOLT_CURVE_MIN_LEVELS = 3;

export interface VfCurveCoverage {
  profile?: string | null;
  applicable?: boolean | null;
  covered?: boolean | null;
  reason?: string | null;
  clockLevels?: number | null;
  clockSpreadMhz?: number | null;
  samples?: { h?: number; m?: number; l?: number } | null;
  cycleMs?: number | null;
  intensity?: number | null;
}
export interface VfCurveSample { s: number; l: 'h' | 'm' | 'l'; f: number }
export interface VfCoverageWindow {
  loadProfile?: string | null;
  curveCoverage?: VfCurveCoverage | null;
}
export function vfUndervoltNoise(b0: number, b1: number | null | undefined, spread0?: number | null, spread1?: number | null): { meanNoiseMhz: number; clockRangeMhz: number } {
  return { meanNoiseMhz: Math.max(50, b1 == null ? 0 : Math.abs(b0 - b1)),
    clockRangeMhz: Math.max(spread0 ?? 0, spread1 ?? 0) };
}
export function isCurveSweepWindow(window: VfCoverageWindow | null | undefined): boolean {
  return window?.loadProfile === 'curve-sweep';
}
export function vfUndervoltCoverageEvidence(window: VfCoverageWindow | null | undefined): { covered: boolean; note: string | null } {
  if (!isCurveSweepWindow(window)) return { covered: true, note: null };
  const coverage = window?.curveCoverage;
  if (coverage?.applicable === true && coverage.covered === true) return { covered: true, note: null };
  const reasons: Record<string, string> = {
    'levels-too-few': 'too few clock levels',
    'spread-too-small': 'clock spread too small',
    'no-samples': 'no sweep samples',
    'not-swept': 'the workload did not sweep',
  };
  return { covered: false, note: 'Sweep coverage: unverified (' + (reasons[coverage?.reason ?? ''] ?? 'coverage unavailable') + ').' };
}

// ---------------------------------------------------------------------------
// VRAM-rung probe coverage (the honest floor)
// ---------------------------------------------------------------------------

/**
 * The render-integrity probe writes one 64-row band per submission onto a
 * rotating verification target. A target holds
 * (TEXTURE_HEIGHT - bandHeight) / bandHeight = 47 band positions, and the
 * allocation reserves four verification targets, so a full (target, band)
 * cycle is 47 x 4 = 188 submissions. A check reads the newest four lagged
 * bands, so consecutive checks OVERLAP in three of them: after N checks only
 * 4 + (N-1) distinct pairs were read. Covering all 188 therefore needs
 * 188 - 4 + 1 = 185 checks, never 188/4 = 47 (which reads ~50 pairs).
 *
 * These are FALLBACKS for a host that does not publish its probe plan; the
 * native status publishes the real cycle for the allocation that ran.
 */
export const VRAM_PROBE_CYCLE_SUBMISSIONS_FALLBACK = 188;
export const VRAM_PROBE_BANDS_PER_CHECK_FALLBACK = 4;

export interface VramProbeCoverageInput {
  /** Completed readbacks in the window (the artifactChecks delta). */
  checks: number;
  /** Submissions in the window (workloadSubmits delta), or null when the host
   *  does not publish the counter. */
  submits?: number | null;
  /** Real wall time of the window in ms. */
  elapsedMs: number;
  /** Probe bands read per check (native `workloadProbeBandsPerCheck`). */
  bandsPerCheck?: number | null;
  /** Submissions in one full (target, band) cycle (native plan). */
  cycleSubmissions?: number | null;
}

export interface VramProbeCoverage {
  /** The window completed at least one full (target, band) cycle. */
  ok: boolean;
  checks: number;
  /** Completed checks per second: provenance, never a hard floor. */
  checkRate: number;
  submits: number | null;
  /** Checks needed to read every (target, band) pair once. */
  requiredChecks: number;
  requiredSubmits: number;
  /** Null when the host did not publish a submission counter. */
  submissionsKnown: boolean;
  /** One sentence naming what is missing, or null when covered. */
  reason: string | null;
}

/**
 * Whether one VRAM-rung window proved anything about the memory path.
 *
 * The criterion is ONE FULL (target, band) CYCLE, not a checks/second floor.
 * A live memory-bound run measured ~67 checks in 24 s (2.8 checks/s): a 4/s
 * floor would be an arbitrary number that can never pass, so the rate is
 * recorded as provenance only. The check requirement is OVERLAP-AWARE
 * (185 at four bands per check): 47 checks read only ~50 distinct pairs, so
 * such a window is low coverage and must not be reported as a pass.
 *
 * A submission counter is required when the host publishes one: reading the
 * bands before the workload has WRITTEN all 188 band positions would compare
 * stale bytes. A host that does not publish submissions is judged on checks
 * alone (and says so), never silently treated as fully covered.
 *
 * The check requirement assumes the steady rotation (every check reads a
 * full set of lagged records); the submission requirement proves the full
 * rotation was written, which is what makes the pair count reachable.
 */
export function vramProbeCoverage(input: VramProbeCoverageInput): VramProbeCoverage {
  const checks = Number.isFinite(input.checks) ? Math.max(0, Math.floor(input.checks)) : 0;
  const seconds = Number.isFinite(input.elapsedMs) && input.elapsedMs > 0 ? input.elapsedMs / 1000 : 0;
  const bands = Number.isFinite(input.bandsPerCheck) && Number(input.bandsPerCheck) >= 1
    ? Math.min(16, Math.floor(Number(input.bandsPerCheck))) : VRAM_PROBE_BANDS_PER_CHECK_FALLBACK;
  const cycle = Number.isFinite(input.cycleSubmissions) && Number(input.cycleSubmissions) >= 1
    ? Math.floor(Number(input.cycleSubmissions)) : VRAM_PROBE_CYCLE_SUBMISSIONS_FALLBACK;
  // Overlap-aware: check N+1 shares bands-1 records with check N, so the
  // distinct pairs read after N checks is bands + (N-1). 47 checks at four
  // bands read ~50 pairs, not 188.
  const requiredChecks = cycle === 0 ? 0 : Math.max(1, cycle - bands + 1);
  const submits = typeof input.submits === 'number' && Number.isFinite(input.submits)
    ? Math.max(0, Math.floor(input.submits)) : null;
  const submissionsKnown = submits !== null;
  const shortChecks = Math.max(0, requiredChecks - checks);
  const shortSubmits = submits === null ? 0 : Math.max(0, cycle - submits);
  const ok = shortChecks === 0 && shortSubmits === 0;
  const reason = ok ? null
    : 'low coverage: ' + checks + ' of ' + requiredChecks + ' checks'
      + (submissionsKnown ? ' and ' + submits + ' of ' + cycle + ' submissions' : ' (submissions unavailable)')
      + ' for one full (target, band) probe cycle'
      + (shortChecks > 0 && shortSubmits > 0 ? '; both are short' : shortChecks > 0 ? '; checks are short' : '; submissions are short') + '.';
  return {
    ok, checks,
    checkRate: seconds > 0 ? checks / seconds : 0,
    submits, requiredChecks, requiredSubmits: cycle, submissionsKnown, reason,
  };
}
