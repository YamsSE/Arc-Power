import type { SegmentEvidence, StabilityLoadProfile } from '../types.ts';

export const STABILITY_CADENCE_DEFAULT_MS = 600;

export type StabilityDialogOutcome =
  | 'passed'
  | 'warning'
  | 'failed'
  | 'aborted'
  | 'cancelled'
  | 'unavailable'
  | 'no-workload';

export function stabilityDialogOutcome(
  outcome: string | null | undefined,
  sampleCount: number,
  thresholdBreaches: number,
): StabilityDialogOutcome {
  switch (outcome) {
    case 'passed':
    case 'warning':
    case 'failed':
    case 'aborted':
    case 'cancelled':
    case 'unavailable':
    case 'no-workload':
      return outcome;
    case 'completed':
      if (sampleCount <= 0) return 'unavailable';
      return thresholdBreaches > 0 ? 'warning' : 'passed';
    default:
      if (sampleCount <= 0) return 'unavailable';
      return thresholdBreaches > 0 ? 'warning' : 'passed';
  }
}

export function stabilityOutcomeLabel(
  outcome: string | null | undefined,
  sampleCount = 0,
  thresholdBreaches = 0,
): string {
  if (!outcome) return 'Ready';
  switch (stabilityDialogOutcome(outcome, sampleCount, thresholdBreaches)) {
    case 'passed': return 'Passed';
    case 'warning': return 'Warning';
    case 'failed': return 'Failed';
    case 'aborted': return 'Aborted';
    case 'cancelled': return 'Cancelled';
    case 'no-workload': return 'No workload detected';
    case 'unavailable': return 'Unavailable';
    default: return 'Ready';
  }
}

export const STABILITY_UNKNOWN_RUN_NOTE =
  'This run is no longer tracked by the host. The last saved report is shown instead.';

/**
 * Copy for the abort reasons the native runtime names on its own. A reason the
 * renderer does not know still falls back to a bare "Aborted": silence is
 * honest, inventing a cause is not.
 */
export const STABILITY_ABORT_REASON_COPY: Readonly<Record<string, string>> = {
  'gpu-temperature': 'Aborted — GPU reached its safety temperature limit',
  'whea': 'Aborted — a WHEA hardware error was recorded during the run',
  'tdr': 'Aborted — GPU hang/TDR: Windows reset the display driver',
  'artifact-error': 'Aborted — artifact readback mismatch in the workload output',
  'workload-error': 'Aborted — the stress workload failed',
  'workload-hung': 'Aborted — GPU hang: the workload stopped retiring work for 1.5 s',
  'workload-stalled': 'Aborted — GPU stopped retiring work and the workload made no progress',
  'not-stressing': 'Aborted — the GPU was not stressed by the workload',
  'driver-fault': 'Aborted — a display driver fault was reported',
  'sysman-reset-required': 'Aborted — Sysman required a device reset',
  'sysman-memory-degraded': 'Aborted — Sysman reported degraded memory',
  'tdr-policy-unsafe': 'Aborted — TDR policy unsafe (Windows waits ~60 s for a GPU hang)',
  'tdr-reboot-pending': 'Aborted — the TDR policy change is pending a Windows restart',
};

/** Exact copy for a known abort reason; anything else is a bare "Aborted". */
export function stabilityAbortReasonCopy(reason: string | null | undefined, abortDetails?: unknown): string {
  if (reason === 'not-stressing' && abortDetails && typeof abortDetails === 'object') {
    const details = abortDetails as Record<string, unknown>;
    const numberText = (value: unknown): string =>
      typeof value === 'number' && Number.isFinite(value) ? String(value) : 'unknown';
    if (details.failedFloor === 'checksPerSec') {
      return "Aborted — the workload's stability checks did not run often enough ("
        + numberText(details.checks) + ' checks, ' + numberText(details.checksPerSec)
        + '/s; the workload can sustain about 3/s)';
    }
    if (details.failedFloor === 'meanPowerW') {
      return 'Aborted — the card drew ' + numberText(details.meanPowerW) + ' W of its '
        + numberText(details.powerLimitW) + ' W limit; the workload is memory-bound and typically sits near half';
    }
  }
  if (typeof reason !== 'string') return 'Aborted';
  // Own keys only: 'constructor'/'toString' must not reach Object.prototype.
  if (!Object.hasOwn(STABILITY_ABORT_REASON_COPY, reason)) return 'Aborted';
  return STABILITY_ABORT_REASON_COPY[reason];
}

/** The host's revert-on-abort state (contract B1). Every field is optional so
 *  an older host that ignores the request still typechecks. */
export type StabilityRevertState = 'none' | 'pending' | 'reverted' | 'failed' | 'unavailable';
export type StabilityRevertTarget = 'stock' | 'lkg';
export interface StabilityRevert {
  revertState?: StabilityRevertState | null;
  reverted?: boolean | null;
  revertTarget?: StabilityRevertTarget | null;
  revertError?: string | null;
}

/**
 * The sentence appended after every abort verdict. A revert the host performed
 * names its target; a failed revert is loud and asks for a manual reset; a
 * pending revert says so. An unavailable/absent revert adds nothing, so a
 * surface that never reverted stays exactly as it was.
 */
export function revertSuffix(revert: StabilityRevert | null | undefined): string {
  if (!revert) return '';
  // A failure is error-severity EVERYWHERE: it outranks any reverted flag a
  // contradictory reply might also carry.
  if (revert.revertState === 'failed') {
    return ' Revert FAILED — reset the tuning manually'
      + (typeof revert.revertError === 'string' && revert.revertError.length > 0
        ? ' (' + revert.revertError + ')'
        : '');
  }
  if (revert.reverted === true || revert.revertState === 'reverted') {
    if (revert.revertTarget === 'stock') return ' Tuning was reverted to stock (driver defaults).';
    if (revert.revertTarget === 'lkg') return ' Tuning was reverted to your last verified tuning.';
    // The host says it reverted but names no target: say only that much.
    return ' Tuning was reverted.';
  }
  if (revert.revertState === 'pending') return ' Reverting the tuning now…';
  return '';
}

/** One surface's revert evidence: suffix, severity, and the state it named. */
export interface StabilityRevertView {
  suffix: string;
  severity: 'error' | 'info';
  state: StabilityRevertState | null;
}

/**
 * Choose the revert evidence a surface renders. A live run owns its own
 * verdict; only when there is no run may the saved report supply the revert
 * fields (a report-only abort with a failed revert must not read bare). The
 * SAME evidence drives the suffix, the severity and the state attribute.
 */
export function stabilityRevertView(
  run: Partial<StabilityRevert> | null | undefined,
  report: Partial<StabilityRevert> | null | undefined,
): StabilityRevertView {
  const evidence = run ? stabilityRevertFields(run) : stabilityRevertFields(report);
  return {
    suffix: revertSuffix(evidence),
    severity: evidence?.revertState === 'failed' ? 'error' : 'info',
    state: evidence?.revertState ?? null,
  };
}

/**
 * The stress DIALOG's revert evidence. The dialog's verdict always comes from
 * the live run, so it must never borrow a saved report's revert row: with no
 * run the dialog is "Ready" and stays free of historical revert copy. One
 * evidence source drives both the verdict and the row.
 */
export function stabilityStressRevertView(
  run: Partial<StabilityRevert> | null | undefined,
  _report: Partial<StabilityRevert> | null | undefined,
): StabilityRevertView {
  if (!run) return { suffix: '', severity: 'info', state: null };
  return stabilityRevertView(run, null);
}

/**
 * Copy the revert fields off a host status/report. Returns null when the host
 * published none (an older host that ignores `onAbort`), so a surface never
 * invents a revert state out of an absent field.
 */
export function stabilityRevertFields(
  source: Partial<StabilityRevert> | null | undefined,
): StabilityRevert | null {
  if (!source) return null;
  const present = source.revertState != null || source.reverted != null
    || source.revertTarget != null || source.revertError != null;
  if (!present) return null;
  return {
    revertState: source.revertState ?? null,
    reverted: source.reverted ?? null,
    revertTarget: source.revertTarget ?? null,
    revertError: source.revertError ?? null,
  };
}

export type StabilityLabTone = StabilityDialogOutcome | 'running' | 'unknown' | 'ready';

export interface StabilityLabStatusView {
  text: string;
  tone: StabilityLabTone;
  note: string | null;
}

/**
 * The stability test badge for the run the store holds.
 *
 * The host answers a run id it no longer knows with `state: 'unknown'` (never
 * null) and keeps a finished run answerable by its id. Both must be told apart
 * from "Ready": an unknown run that fell through to the last report's outcome
 * read as a fresh verdict, and a null reply left the panel showing stale
 * progress. `reportOutcome` is only used for a run the host no longer has a
 * status for at all (the event missed before the panel mounted).
 */
/** The badge text/severity: reported revert failures show even on a cancelled
 *  terminal, and the SAME evidence drives the text and the error styling. */
export interface StabilityLabBadgeView {
  text: string;
  severity: 'error' | 'info';
  state: StabilityRevertState | null;
}

export function stabilityLabBadgeView(
  view: StabilityLabStatusView,
  run: Partial<StabilityRevert> | null | undefined,
  report: Partial<StabilityRevert> | null | undefined,
): StabilityLabBadgeView {
  const revert = stabilityRevertView(run, report);
  const show = revert.severity === 'error' || view.tone === 'aborted';
  return {
    text: view.text + (show ? revert.suffix : ''),
    severity: revert.severity,
    state: revert.state,
  };
}

export function stabilityLabStatusView(
  run: { state?: string | null; outcome?: string | null; known?: boolean } | null | undefined,
  reportOutcome: string | null | undefined,
  sampleCount: number,
  thresholdBreaches: number,
): StabilityLabStatusView {
  if (run?.state === 'running') return { text: 'Running', tone: 'running', note: null };
  if (run?.state === 'unknown' || run?.known === false) {
    return { text: 'Run unavailable', tone: 'unknown', note: STABILITY_UNKNOWN_RUN_NOTE };
  }
  const outcome = run?.outcome ?? reportOutcome ?? null;
  return {
    text: stabilityOutcomeLabel(outcome, sampleCount, thresholdBreaches),
    tone: outcome ? stabilityDialogOutcome(outcome, sampleCount, thresholdBreaches) : 'ready',
    note: null,
  };
}

/** The honest scope sentence for an autonomous run: it exercised clock-range
 *  coverage under varied load - never claim every P-State was tested. */
export const STABILITY_AUTONOMOUS_COVERAGE_COPY =
  'clock-range coverage under varied load';

export type StabilitySegmentDisplayVerdict =
  | StabilityDialogOutcome
  | 'inconclusive'
  | 'not-measured';

export interface StabilitySegmentOutcomeInput {
  loadProfile?: StabilityLoadProfile | string | null;
  /** The live segment mode (SegmentEvidence.mode vocabulary); its presence
   *  marks a segmented run even when no profile was echoed back. */
  mode?: string | null;
  sampleCount?: number;
  thresholdBreaches?: number;
}

export interface StabilitySegmentOutcomeView {
  verdict: StabilitySegmentDisplayVerdict;
  label: string;
  copy: string;
  /** True when this run is segmented (autonomous): evidence decides. */
  segmented: boolean;
  passCount: number;
  failCount: number;
  inconclusiveCount: number;
}

/**
 * The display verdict for a segmented (autonomous) run, fail-closed:
 *
 * - ANY 'fail' segment => 'failed'; ANY 'inconclusive' segment (including a
 *   verdict this build does not know) => never 'passed'.
 * - A terminal run outcome (aborted/failed/cancelled/unavailable/
 *   no-workload) outranks all-pass evidence: evidence collected before an
 *   abort is not a pass. A missing run outcome is inconclusive, not passed.
 * - Missing/empty evidence on a segmented run => 'not-measured', never a pass.
 * - A non-segmented run (soak/curve-sweep, no evidence, no mode) keeps the
 *   exact legacy mapping above - segmented=false, copy empty.
 */
export function stabilitySegmentOutcome(
  evidence: readonly SegmentEvidence[] | null | undefined,
  runOutcome: string | null | undefined,
  input?: StabilitySegmentOutcomeInput,
): StabilitySegmentOutcomeView {
  const list = evidence ?? [];
  let passCount = 0;
  let failCount = 0;
  let inconclusiveCount = 0;
  for (const segment of list) {
    if (segment?.verdict === 'pass') passCount += 1;
    else if (segment?.verdict === 'fail') failCount += 1;
    else inconclusiveCount += 1;
  }
  const sampleCount = input?.sampleCount ?? 0;
  const thresholdBreaches = input?.thresholdBreaches ?? 0;
  const segmented =
    input?.loadProfile === 'autonomous'
    || (typeof input?.mode === 'string' && input.mode.length > 0)
    || list.length > 0;
  const counts = { passCount, failCount, inconclusiveCount };
  if (!segmented) {
    return {
      verdict: stabilityDialogOutcome(runOutcome, sampleCount, thresholdBreaches),
      label: stabilityOutcomeLabel(runOutcome, sampleCount, thresholdBreaches),
      copy: '',
      segmented: false,
      ...counts,
    };
  }
  if (list.length === 0) {
    return {
      verdict: 'not-measured',
      label: 'Not measured',
      copy: 'No segment evidence was recorded for this autonomous run \u2014 the result was not measured, not passed.',
      segmented: true,
      ...counts,
    };
  }
  if (failCount > 0) {
    return {
      verdict: 'failed',
      label: 'Failed',
      copy: 'Failed \u2014 ' + failCount + ' of ' + list.length + ' segments did not pass (' + STABILITY_AUTONOMOUS_COVERAGE_COPY + ').',
      segmented: true,
      ...counts,
    };
  }
  if (runOutcome == null || runOutcome === '') {
    return {
      verdict: 'inconclusive',
      label: 'Inconclusive',
      copy: 'Inconclusive \u2014 the run reported no outcome, so all-pass segments cannot be called a pass.',
      segmented: true,
      ...counts,
    };
  }
  const dialog = stabilityDialogOutcome(runOutcome, sampleCount, thresholdBreaches);
  if (dialog !== 'passed' && dialog !== 'warning') {
    return {
      verdict: dialog,
      label: stabilityOutcomeLabel(runOutcome, sampleCount, thresholdBreaches),
      copy: 'The run ended as ' + dialog + ' \u2014 segment evidence collected before it ended is not a pass.',
      segmented: true,
      ...counts,
    };
  }
  if (inconclusiveCount > 0) {
    return {
      verdict: 'inconclusive',
      label: 'Inconclusive',
      copy: 'Inconclusive \u2014 ' + inconclusiveCount + ' of ' + list.length + ' segments produced no trustworthy verdict, so the run cannot be called passed.',
      segmented: true,
      ...counts,
    };
  }
  if (dialog === 'warning') {
    return {
      verdict: 'warning',
      label: 'Warning',
      copy: 'Warning \u2014 every segment passed, but the run reported threshold breaches.',
      segmented: true,
      ...counts,
    };
  }
  return {
    verdict: 'passed',
    label: 'Passed',
    copy: 'Passed \u2014 ' + STABILITY_AUTONOMOUS_COVERAGE_COPY + ' across ' + passCount + ' segments.',
    segmented: true,
    ...counts,
  };
}
