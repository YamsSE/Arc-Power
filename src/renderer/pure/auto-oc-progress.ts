// Arc Power - Auto Tuning progress dial math (pure, DOM-free).
//
// The dial's denominator is the PLAN (every non-skipped stage step plus the
// reserved validation rows); the numerator is the rows that reached
// passed/failed. The inner window ring is the real elapsed / expected seconds
// of the active row, not a planned percentage.

import {
  AUTO_OC_CADENCE_MS,
  AUTO_OC_FINAL_VALIDATION_SEC,
  AUTO_OC_FINAL_VALIDATION_STEP_DOWNS,
  AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE,
  AUTO_OC_VRAM_SETTLE_SEC,
  type AutoOcOffsetStatus,
  type AutoOcStageName,
  type AutoOcStagedPlan,
} from './auto-oc.ts';
import { formatAutoTuningSummary } from './window-verdict.ts';
import { stabilityTestSummary } from './stability-copy.ts';

/** The final stability test's REAL request values: the shared summary line. */
const FINAL_VALIDATION_PARAMS = {
  durationSec: AUTO_OC_FINAL_VALIDATION_SEC,
  loadProfile: 'autonomous' as const,
  cadenceMs: AUTO_OC_CADENCE_MS,
};
/** The final stability test row's user-facing name (one workload, one name). */
const FINAL_VALIDATION_LABEL = 'final stability test';

/** Structural view of one `AutoOcRunStep` (the runner type is not imported). */
export interface AutoOcProgressRow {
  stage: AutoOcStageName;
  value: number;
  state: string;
  finalValidation?: boolean;
  /** A row-specific caption (the search/VF plans use it). */
  label?: string;
  /** Optional chip override for the shared progress band (VF plans). */
  chip?: string;
  /** Optional chip value when the label is a full caption. */
  chipValue?: string;
}

export interface AutoOcPlannedRows {
  /** Non-skipped stage steps. */
  stageRows: number;
  /** Reserved validation rows: one with VRAM, 1 + core step-downs without. */
  validationRows: number;
  /** Always zero now that VRAM has one combined validation, not confirmations. */
  confirmRows: number;
  /** Reserved reverted-tuple retests the plan shape can emit: the VRAM
   *  escalation ladder plus the core-failure retest, or the one explicit
   *  crash-recovery retest row. */
  retestRows: number;
  /** Reserved zero-check retests: one per PL/voltage stage that can run. */
  windowRetryRows: number;
  /** The denominator; never below 1. */
  total: number;
}

export function autoOcPlannedRows(
  plan: AutoOcStagedPlan | null | undefined,
  retest = false,
): AutoOcPlannedRows {
  if (!plan) {
    return { stageRows: 0, validationRows: 0, confirmRows: 0, retestRows: retest ? 1 : 0, windowRetryRows: 0, total: 1 };
  }
  let stageRows = 0;
  for (const stage of plan.stages) {
    if (stage.skipReason !== null) continue;
    stageRows += stage.steps.length;
  }
  const core = plan.stages.find((stage) => stage.stage === 'core');
  const vram = plan.stages.find((stage) => stage.stage === 'vram');
  const coreCanRun = core && core.skipReason === null && core.steps.length > 0;
  const vramCanRun = vram && vram.skipReason === null && vram.steps.length > 0;
  // The VRAM path emits ONE combined tuple validation row and no per-candidate
  // confirmations; the no-VRAM core path still reserves its real step-downs.
  const validationRows = coreCanRun ? (vramCanRun ? 1 : 1 + AUTO_OC_FINAL_VALIDATION_STEP_DOWNS) : 0;
  const confirmRows = 0;
  // Only rows the shape can emit: a VRAM plan reserves its escalation rungs
  // plus the core-failure retest; a plan without VRAM emits none of them. An
  // explicit crash-recovery retest reserves its one row.
  const retestRows = (vramCanRun ? 3 : 0) + (retest ? 1 : 0);
  // A PL or voltage window that measures no artifact check is retested once;
  // the dial reserves that extra window up front so a retest cannot push a run
  // past 100 %.
  const windowRetryRows = plan.stages.filter((stage) => (stage.stage === 'pl' || stage.stage === 'voltage')
    && stage.skipReason === null && stage.steps.length > 0).length;
  return { stageRows, validationRows, confirmRows, retestRows, windowRetryRows,
    total: Math.max(1, stageRows + validationRows + confirmRows + retestRows + windowRetryRows) };
}

/** A row is resolved once it has a verdict (passed or failed), not while it runs. */
export function autoOcResolvedRows(rows: readonly AutoOcProgressRow[] | null | undefined): number {
  if (!Array.isArray(rows)) return 0;
  let resolved = 0;
  for (const row of rows) {
    if (row.state === 'passed' || row.state === 'failed') resolved += 1;
  }
  return resolved;
}

/** Integer percentage, clamped to 0..100 (0 when the plan is empty). */
export function autoOcPercent(resolved: number, total: number): number {
  if (!Number.isFinite(resolved) || !Number.isFinite(total) || total <= 0) return 0;
  const percent = Math.round((Math.max(0, resolved) / total) * 100);
  return Math.max(0, Math.min(100, percent));
}

/**
 * The expected seconds of one window. The one final/combined validation is the
 * 60 s window; a VRAM step also pays its 3 s settle.
 */
export function autoOcWindowSeconds(
  row: AutoOcProgressRow | null | undefined,
  plan: AutoOcStagedPlan | null | undefined,
): number {
  if (!row) return 0;
  if (row.finalValidation) return AUTO_OC_FINAL_VALIDATION_SEC;
  const stage = plan?.stages.find((entry) => entry.stage === row.stage) ?? null;
  const soak = stage && Number.isFinite(stage.soakSeconds) ? stage.soakSeconds : 20;
  return row.stage === 'vram' ? soak + AUTO_OC_VRAM_SETTLE_SEC : soak;
}

/** Elapsed/expected clamped to 0..0.98 so the window ring never completes early. */
export function autoOcWindowRatio(elapsedMs: number, expectedSec: number): number {
  if (!Number.isFinite(elapsedMs) || !Number.isFinite(expectedSec) || expectedSec <= 0) return 0;
  return Math.max(0, Math.min(0.98, elapsedMs / (expectedSec * 1000)));
}

export const AUTO_OC_ROW_CREDIT_MAX = 0.9;
export const AUTO_OC_CREDIT_FRACTION_CAP = 0.999;

export interface AutoOcCreditInput {
  /** Rows with state passed|failed. */
  resolved: number;
  /** The plan denominator (autoOcPlannedRows().total / totalRows). */
  total: number;
  /** 0..1 elapsed/expected of the active row; 0 when none. */
  activeFraction: number;
  applied: boolean;
}

export interface AutoOcCredit {
  /** Continuous 0..1 for the ring. */
  fraction: number;
  /** Integer 0..100 for the label and aria-valuenow. */
  percent: number;
  /** The in-flight row's credit, in rows. */
  activeCredit: number;
}

function finiteOrZero(value: number): number {
  return Number.isFinite(value) ? value : 0;
}

/**
 * Credit progress: resolved rows plus a capped fraction of the in-flight row.
 * Only `applied` may reach 100 %, and a fully resolved run that is not applied
 * stays strictly below it.
 */
export function autoOcCredit(input: AutoOcCreditInput): AutoOcCredit {
  const total = Math.max(1, Math.floor(finiteOrZero(input.total)));
  const resolved = Math.min(total, Math.max(0, Math.floor(finiteOrZero(input.resolved))));
  const activeFraction = resolved >= total ? 0 : Math.min(1, Math.max(0, finiteOrZero(input.activeFraction)));
  const activeCredit = activeFraction * AUTO_OC_ROW_CREDIT_MAX;
  const fraction = input.applied
    ? 1
    : Math.min(AUTO_OC_CREDIT_FRACTION_CAP, (resolved + activeCredit) / total);
  // +1e-9 so an exact 0.99 fraction (18.81/19 in floats) reads 99, not 98.
  const percent = input.applied ? 100 : Math.min(99, Math.floor(fraction * 100 + 1e-9));
  return { fraction, percent, activeCredit };
}

/** "7 / 19 steps"; "—" when the plan denominator is empty. */
export function autoOcStepText(resolved: number, total: number): string {
  const denominator = Math.floor(finiteOrZero(total));
  if (denominator < 1) return '—';
  const numerator = Math.min(denominator, Math.max(0, Math.floor(finiteOrZero(resolved))));
  return numerator + ' / ' + denominator + ' steps';
}

/**
 * The denominator to DISPLAY: the planned upper bound while a run is in
 * flight, the resolved count once the phase is terminal, so a finished run
 * reads n / n instead of n / planned. This only changes the count text: the
 * credit and its 99 % cap keep using the planned total, so n / n never
 * implies success.
 */
export function autoOcDisplayTotal(
  resolved: number,
  total: number,
  phase: string | null | undefined,
): number {
  if (phase === 'completed' || phase === 'failed' || phase === 'cancelled') {
    return Math.max(1, Math.floor(finiteOrZero(resolved)));
  }
  return Math.floor(finiteOrZero(total));
}

export interface AutoOcPassTally {
  passed: number;
  failed: number;
  held: number;
  skipped: number;
  pending: number;
  running: number;
  total: number;
}

/** Count the row states; an unknown state counts as pending. */
export function autoOcPassTally(rows: readonly AutoOcProgressRow[] | null | undefined): AutoOcPassTally {
  const tally: AutoOcPassTally = { passed: 0, failed: 0, held: 0, skipped: 0, pending: 0, running: 0, total: 0 };
  if (!Array.isArray(rows)) return tally;
  for (const row of rows) {
    tally.total += 1;
    if (row.state === 'passed') tally.passed += 1;
    else if (row.state === 'failed') tally.failed += 1;
    else if (row.state === 'held') tally.held += 1;
    else if (row.state === 'skipped') tally.skipped += 1;
    else if (row.state === 'running' || row.state === 'applying' || row.state === 'soaking') tally.running += 1;
    else tally.pending += 1;
  }
  return tally;
}

/** "12 passed", "12 passed · 1 failed", "0 passed"; "—" for an empty tally. */
export function autoOcTallyText(tally: AutoOcPassTally): string {
  if (!tally || tally.total === 0) return '—';
  const parts: string[] = [tally.passed + ' passed'];
  if (tally.failed > 0) parts.push(tally.failed + ' failed');
  if (tally.held > 0) parts.push(tally.held + ' held');
  if (tally.skipped > 0) parts.push(tally.skipped + ' skipped');
  if (tally.running > 0) parts.push(tally.running + ' running');
  return parts.join(' · ');
}

/**
 * Nominal planned seconds: non-skipped stage steps (plus the VRAM settle), one
 * zero-check retest per PL/voltage stage, and the one 60 s validation - never
 * the reserved step-downs.
 */
export function autoOcPlannedSeconds(plan: AutoOcStagedPlan | null | undefined): number | null {
  if (!plan) return null;
  let seconds = 0;
  for (const stage of plan.stages) {
    if (stage.skipReason !== null) continue;
    const perStep = Number(stage.soakSeconds) + (stage.stage === 'vram' ? AUTO_OC_VRAM_SETTLE_SEC : 0);
    seconds += Math.max(0, stage.steps.length) * perStep;
    if ((stage.stage === 'pl' || stage.stage === 'voltage') && stage.steps.length > 0) {
      seconds += Math.max(0, Number(stage.soakSeconds) || 0);
    }
  }
  const core = plan.stages.find((stage) => stage.stage === 'core');
  if (core && core.skipReason === null && core.steps.length > 0) {
    seconds += AUTO_OC_FINAL_VALIDATION_SEC;
    seconds += autoOcPlannedRows(plan).retestRows * AUTO_OC_FINAL_VALIDATION_SEC;
  }
  return Math.round(seconds);
}

/** "4:05", "1:02:03"; negatives/NaN -> "0:00". */
export function autoOcClockText(seconds: number): string {
  const safe = Number.isFinite(seconds) ? Math.max(0, Math.floor(seconds)) : 0;
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  const secs = safe % 60;
  if (hours > 0) return hours + ':' + String(minutes).padStart(2, '0') + ':' + String(secs).padStart(2, '0');
  return minutes + ':' + String(secs).padStart(2, '0');
}

function rowValue(row: AutoOcProgressRow): string {
  if (row.stage === 'voltage') return (row.value > 0 ? '+' : '') + row.value.toFixed(3) + ' V';
  if (row.stage === 'pl') return Math.round(row.value * 10) / 10 + ' W';
  if (row.stage === 'vram') return row.value + ' MHz';
  return (row.value > 0 ? '+' : '') + row.value + ' MHz';
}

export interface AutoOcRowLabelParts {
  chip: string;
  value: string;
}

/** The stage chip + display value, sharing autoOcProgressRowLabel's formatting. */
export function autoOcRowLabelParts(
  row: AutoOcProgressRow | null | undefined,
): AutoOcRowLabelParts | null {
  if (!row) return null;
  if (row.chip) return { chip: row.chip, value: row.chipValue ?? row.label ?? rowValue(row) };
  if (row.label) return { chip: 'VF step', value: row.label };
  if (row.finalValidation) return { chip: FINAL_VALIDATION_LABEL, value: rowValue({ ...row, finalValidation: false }) };
  if (row.stage === 'pl') return { chip: 'power limit', value: rowValue(row) };
  if (row.stage === 'voltage') return { chip: 'voltage', value: rowValue(row) };
  if (row.stage === 'vram') return { chip: 'VRAM', value: rowValue(row) };
  return { chip: 'core offset', value: rowValue(row) };
}

export type AutoOcProgressAriaState = 'idle' | 'running' | 'complete' | 'failed';

/** The progressbar's aria-valuetext. */
export function autoOcProgressAriaText(
  resolved: number,
  total: number,
  state: AutoOcProgressAriaState,
  percent = autoOcPercent(resolved, total),
): string {
  if (state === 'complete') return 'Complete';
  if (state === 'failed') return 'Failed at step ' + Math.max(resolved, 1) + ' of ' + total;
  if (resolved <= 0) return 'Not started';
  return resolved + ' of ' + total + ' steps, ' + percent + ' percent';
}

/** A short label for the caption ("core +75 MHz", "final stability test +150 MHz"). */
export function autoOcProgressRowLabel(row: AutoOcProgressRow | null | undefined): string {
  if (!row) return '';
  if (row.label) return row.label;
  const value = row.stage === 'voltage'
    ? (row.value > 0 ? '+' : '') + row.value.toFixed(3) + ' V'
    : row.stage === 'pl'
      ? Math.round(row.value * 10) / 10 + ' W'
      : row.stage === 'vram'
        ? row.value + ' MHz'
        : (row.value > 0 ? '+' : '') + row.value + ' MHz';
  if (row.finalValidation) return FINAL_VALIDATION_LABEL + ' ' + value;
  if (row.stage === 'vram') return 'VRAM ' + value;
  if (row.stage === 'pl') return 'power limit ' + value;
  if (row.stage === 'voltage') return 'voltage ' + value;
  return 'core offset ' + value;
}

export type AutoOcProgressTone = 'idle' | 'running' | 'success' | 'error' | 'warn' | 'neutral';

export interface AutoOcDialStatus {
  phase: string;
  applied: boolean;
  message: string;
  failure: { detail: string } | null;
  activeIndex: number;
  steps: readonly AutoOcProgressRow[];
}

export interface AutoOcDialInput {
  running: boolean;
  cancelled: boolean;
  preview: boolean;
  gateEnabled: boolean;
  gateReason: string;
  refusal: string | null;
  message: string;
  status: AutoOcDialStatus | null;
  /** Crash-recovery tri-state of the frequency-offset control. Absent keeps
   *  the pre-recovery caption behaviour. */
  offsetStatus?: AutoOcOffsetStatus;
}

export interface AutoOcDialState {
  tone: AutoOcProgressTone;
  head: string;
  sub: string;
  /** Full uncapped caption text when `sub` was shortened (CD2/CD3). */
  subDetail?: string;
}

/**
 * The caption/state matrix. State is always named in the head text, so the
 * tone colour is never the only signal. The visible caption is capped at
 * the shared 120-char summary budget; the full text rides along as
 * `subDetail` so the render layer can offer it one keyboard activation away.
 */
export function autoOcDialState(input: AutoOcDialInput): AutoOcDialState {
  const state = autoOcDialStateRaw(input);
  const sub = formatAutoTuningSummary(state.sub);
  return sub === state.sub ? state : { ...state, sub, subDetail: state.sub };
}

function autoOcDialStateRaw(input: AutoOcDialInput): AutoOcDialState {
  const status = input.status;
  // A preflight refusal only owns the caption BEFORE a run. Once a sweep is in
  // flight or finished, the dial reports the run (the refusal still shows in
  // the preflight section).
  if (!status && !input.running) {
    // A failed/contradicted capability read is NOT driver truth: say the
    // control is unavailable instead of repeating "this GPU has no writable
    // frequency offset", which only a proven unsupported read may claim.
    if (input.offsetStatus === 'unavailable') {
      return { tone: 'warn', head: 'Unavailable', sub: AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE };
    }
    if (input.refusal) return { tone: 'warn', head: 'Blocked', sub: input.refusal };
    if (!input.gateEnabled && !input.preview) {
      return { tone: 'warn', head: 'Locked', sub: input.gateReason || 'Auto Tuning is locked in this build.' };
    }
    return {
      tone: 'idle',
      head: 'Ready',
      sub: input.message
        || (input.preview ? 'Preview run — no GPU writes.' : 'Plan ready — start when you are.'),
    };
  }
  if (input.running || status?.phase === 'running') {
    if (input.cancelled) {
      return { tone: 'neutral', head: 'Cancelling', sub: 'Finishing the current step, then restoring.' };
    }
    if (/^Stepping back/.test(input.message)) {
      return { tone: 'warn', head: 'Stepping back', sub: input.message };
    }
    const row = status && status.activeIndex >= 0 ? status.steps[status.activeIndex] : null;
    if (row) {
      const label = autoOcProgressRowLabel(row);
      if (row.finalValidation) {
        return {
          tone: 'running',
          head: 'Validating ' + label.replace(FINAL_VALIDATION_LABEL + ' ', ''),
          sub: 'Final hold · ' + stabilityTestSummary(FINAL_VALIDATION_PARAMS),
        };
      }
      if (row.state === 'applying') {
        return { tone: 'running', head: 'Applying ' + label, sub: 'Verifying the driver read-back' };
      }
      if (row.state === 'soaking') {
        return { tone: 'running', head: 'Testing ' + label, sub: 'Window in progress' };
      }
      // Every step's pending window says "Testing", never "Preparing":
      // the step is under test the moment it owns the dial.
      return { tone: 'running', head: 'Testing ' + label, sub: input.message };
    }
    return { tone: 'running', head: 'Tuning', sub: input.message || 'Running the staged sweep.' };
  }
  if (status?.phase === 'restoring') {
    return { tone: 'neutral', head: 'Restoring', sub: status.message || 'Returning to the pre-sweep settings.' };
  }
  if (status?.phase === 'cancelled') {
    return { tone: 'neutral', head: 'Cancelled', sub: status.message || 'The pre-sweep settings were restored.' };
  }
  if (status?.phase === 'failed') {
    return {
      tone: 'error',
      head: 'Stopped',
      sub: status.failure?.detail || status.message || 'The sweep did not finish.',
    };
  }
  if (status?.applied) {
    return { tone: 'success', head: 'Complete', sub: 'Applied and verified; the profile is active.' };
  }
  if (status?.phase === 'completed') {
    return { tone: 'neutral', head: 'Finished', sub: status.message || 'No tuned settings were kept.' };
  }
  return { tone: 'idle', head: 'Ready', sub: input.message || 'Plan ready — start when you are.' };
}
