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

export type StabilityLabTone = StabilityDialogOutcome | 'running' | 'unknown' | 'ready';

export interface StabilityLabStatusView {
  text: string;
  tone: StabilityLabTone;
  note: string | null;
}

/**
 * The Stability Lab badge for the run the store holds.
 *
 * The host answers a run id it no longer knows with `state: 'unknown'` (never
 * null) and keeps a finished run answerable by its id. Both must be told apart
 * from "Ready": an unknown run that fell through to the last report's outcome
 * read as a fresh verdict, and a null reply left the panel showing stale
 * progress. `reportOutcome` is only used for a run the host no longer has a
 * status for at all (the event missed before the panel mounted).
 */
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

