// Pure classification of a pending Auto-OC journal record for the modal's
// interrupted-run block. Kept DOM-free so the rule is unit-testable:
// a retained SWEEP journal (any pending phase, not a manual lease) means
// a previous Auto Tuning run was interrupted and its restore is
// unverified, so starts stay blocked across close/reopen on either tab.
// The same module validates the host's verified summary into an explicit
// retest candidate - only when the data is finite, live-range-supported and
// mode-consistent.

import type { VfCurveRange } from '../types.ts';
import type { AutoOcOffsetStatus, AutoOcRange } from './auto-oc.ts';
import { isValidNativeVfCurve, type VfCurvePoint } from './vf-curve.ts';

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

/** The verified summary the host may attach to an interrupted-run notice.
 *  Every field is UNTRUSTED: `autoOcRetestCandidate` is the only reader. */
export interface InterruptedVerifiedSummary {
  targetMhz?: unknown;
  lastVerifiedMhz?: unknown;
  verifiedCurve?: unknown;
}

/** What an explicit retest would re-apply, proven from the notice + live caps. */
export interface RetestCandidate {
  /** The verified core offset to re-apply (0 when the run was VF-only). */
  coreMhz: number;
  /** The verified VF curve for a VF run; null for a core run. */
  vfCurve: VfCurvePoint[] | null;
}

export interface RetestCandidateInput {
  mode: 'core' | 'vf' | null | undefined;
  verified: InterruptedVerifiedSummary | null | undefined;
  /** Live core-offset range in display MHz (the unit lastVerifiedMhz is in). */
  coreRange: AutoOcRange | null | undefined;
  /** Live VF range; required before a verified curve can be trusted. */
  vfRange: VfCurveRange | null | undefined;
}

/**
 * Validate an untrusted interrupted-run verified summary into a retest
 * candidate, or null.
 *
 * A candidate needs finite numbers, a last-verified core value inside the
 * LIVE supported range, a mode-consistent payload (a core run never carries a
 * VF block; a VF run requires a valid `isValidNativeVfCurve` curve and zero
 * scalar offsets), and - for VF - a readable live VF range. Anything absent,
 * malformed or inconsistent yields null: the UI then offers no retest rather
 * than re-applying a value it cannot prove.
 */
export function autoOcRetestCandidate(input: RetestCandidateInput): RetestCandidate | null {
  const verified = input.verified;
  if (!verified || typeof verified !== 'object' || Array.isArray(verified)) return null;
  const target = verified.targetMhz;
  const last = verified.lastVerifiedMhz;
  if (typeof target !== 'number' || !Number.isFinite(target)) return null;
  if (typeof last !== 'number' || !Number.isFinite(last)) return null;
  const range = input.coreRange;
  if (!range || !Number.isFinite(range.min) || !Number.isFinite(range.max) || range.max < range.min) return null;
  if (target < range.min || target > range.max) return null;
  if (last < range.min || last > range.max) return null;
  const curve = verified.verifiedCurve;
  if (input.mode === 'vf') {
    // A VF journal keeps the scalar offsets at zero, and its curve is the
    // only verified tuple. Without a live VF range nothing can prove it.
    if (last !== 0) return null;
    if (!input.vfRange) return null;
    if (!isValidNativeVfCurve(curve as VfCurvePoint[] | null | undefined, input.vfRange)) return null;
    return {
      coreMhz: 0,
      vfCurve: (curve as VfCurvePoint[]).map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz })),
    };
  }
  if (input.mode !== 'core') return null;
  // A core sweep never writes a curve; a VF block here is a different run.
  if (curve !== undefined && curve !== null) return null;
  return { coreMhz: last, vfCurve: null };
}

export interface RetestGateInput {
  /** Crash-recovery tri-state of the frequency-offset control. */
  offsetStatus: AutoOcOffsetStatus;
  /** The last capabilities read failed. */
  capsUnverified: boolean;
  /** The interrupted restore is verified ('restored' or no pending journal). */
  restoreVerified: boolean;
  /** A TDR decision owns the next action. */
  tdrDecisionPending: boolean;
  /** A run, recovery or result fly-in is active. */
  runActive: boolean;
}

/**
 * The ONE gate for the "Re-test last verified settings" button: healthy
 * (proven) caps, a verified restore, no pending TDR decision, no active run,
 * and - enforced by the caller - a validated verified payload.
 */
export function autoOcRetestAllowed(input: RetestGateInput): boolean {
  return input.offsetStatus === 'supported'
    && !input.capsUnverified
    && input.restoreVerified
    && !input.tdrDecisionPending
    && !input.runActive;
}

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
