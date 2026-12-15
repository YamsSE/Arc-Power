// Pure classification of a pending Auto-OC journal record for the modal's
// interrupted-run block. Kept DOM-free so the rule is unit-testable:
// a retained SWEEP journal (any pending phase, not a manual lease) means
// a previous Auto Tuning run was interrupted and its restore is
// unverified, so starts stay blocked across close/reopen on either tab.

export interface SweepJournalLike {
  runId?: unknown;
  phase?: unknown;
  stage?: unknown;
  vf?: unknown;
}

export interface InterruptedSweepNotice {
  runId: string;
  mode: 'core' | 'vf';
  outcome: 'failed';
  error: string;
}

export const SWEEP_JOURNAL_BLOCKED_ERROR =
  'Previous run interrupted; restore not verified.';

/**
 * The blocked notice a pending sweep journal implies, or null when the
 * record carries no sweep claim: absent, completed, malformed, or a
 * manual tuning-revert lease (stage 'manual' belongs to the revert
 * finalizer, not to an Auto Tuning run, and must never block here).
 * Pending mirrors the host rule: every phase except 'completed'.
 */
export function sweepJournalInterruptedNotice(
  journal: SweepJournalLike | null | undefined,
): InterruptedSweepNotice | null {
  if (!journal || typeof journal.runId !== 'string' || journal.runId.length === 0) return null;
  if (journal.phase === 'completed') return null;
  if (journal.stage === 'manual') return null;
  const mode: 'core' | 'vf' = journal.stage === 'vf' || journal.vf ? 'vf' : 'core';
  return {
    runId: journal.runId,
    mode,
    outcome: 'failed',
    error: SWEEP_JOURNAL_BLOCKED_ERROR,
  };
}
