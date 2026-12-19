// Auto Tuning recovery transaction decisions (pure, DOM-free).
//
// The host owns every recovery decision; the renderer only:
// - decides whether the native transaction is offered at all (bridge method
//   present AND a real, non-mock host),
// - builds the request from its own read (a HINT the host re-derives),
// - maps the reply to one honest toast, and
// - never claims success without readBackProven and a settled journal.
import type { RecoveryTransactionReply, RecoveryTransactionRequest } from '../types.ts';
import type { ExpectedGpuApplyTarget } from './gpu-apply-target.ts';

/** The exact fail-closed sentence the recovery card keeps when the native
 *  transaction is unavailable (old host, mock/preview, no bridge method). */
export const RECOVERY_UNAVAILABLE_MESSAGE =
  'Reset is unavailable because exclusive access cannot be verified. No recovery writes will be made; seek support.';

/** Concise help when the transaction IS available. */
export const RECOVERY_TRANSACTION_HELP = 'Restores driver defaults and clears the interrupted run.';

/** The timeout is not a failure to retry: the host worker still owns the
 *  recovery flight, the write fence and the journal until it decides. */
export const RECOVERY_STILL_RUNNING_MESSAGE = 'Recovery is still running';

/** Bounded backoff before the timeout's busy state is relaxed. */
export const RECOVERY_SETTLE_DELAYS_MS = [500, 1000, 2000, 4000] as const;

export const RECOVERY_IDENTITY_MESSAGE =
  'This GPU could not be identified for a recovery write.';

/** The bridge surface the availability check needs (the preload global). */
export interface RecoveryBridgeLike {
  recoveryTransaction?: unknown;
}

/**
 * Whether the host can run the transaction. The preload method IS the host's
 * support report: an old host does not expose it, and a mock/preview host
 * refuses every recovery write, so the UI keeps its disabled fail-closed
 * state instead of promising an action that cannot run.
 */
export function recoveryTransactionAvailable(
  api: RecoveryBridgeLike | null | undefined,
  mockOrPreview: boolean,
): boolean {
  return typeof api?.recoveryTransaction === 'function' && mockOrPreview !== true;
}

/** The request for a Reset or a merged Deactivate & Revert. Null when the
 *  renderer cannot prove a physical target (the host refuses ordinals alone). */
export function recoveryTransactionRequest(input: {
  kind: 'reset' | 'both';
  expectedTarget: ExpectedGpuApplyTarget | null;
  activeProfileId: string | null;
}): RecoveryTransactionRequest | null {
  if (!input.expectedTarget) return null;
  return {
    kind: input.kind === 'both' ? 'deactivate-reset' : 'reset',
    expectedTarget: input.expectedTarget,
    expectedActiveProfileId: input.activeProfileId,
  };
}

/** The exact stock-reset request for a retained journal record, or null when
 *  the renderer does not hold an exact pending record to reconcile. */
export function stockRecoveryRequest(input: {
  expectedTarget: ExpectedGpuApplyTarget | null;
  journal: { phase?: string } | null | undefined;
}): RecoveryTransactionRequest | null {
  if (!input.expectedTarget) return null;
  if (!input.journal || input.journal.phase === 'completed') return null;
  return {
    kind: 'reset',
    expectedTarget: input.expectedTarget,
    expectedActiveProfileId: null,
  };
}

export type RecoveryReplyTone = 'success' | 'error' | 'info';

export interface RecoveryReplyOutcome {
  success: boolean;
  tone: RecoveryReplyTone;
  title: string;
  message: string;
  /** The journal must stay visible: nothing was proven. */
  keepJournal: boolean;
  timedOut: boolean;
}

const PROVEN_STATUSES = new Set(['stock-proven', 'stock-proven-profile-cleared', 'already-stock']);

/** The core frequency offset the reply's own read-back still carries, or null
 *  when it is zero/absent. Recovery's job is to clear it, so a residual means
 *  the host status cannot be trusted even when it claims a proven stock. */
function coreOffsetResidual(reply: RecoveryTransactionReply): number | null {
  const value = reply.state?.gpuFreqOffsetMhz;
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  return Math.abs(value) <= 1e-6 ? null : value;
}

/** The UI state a reply asks for. A timeout keeps the busy/notice state and
 *  forbids a retry until the bounded journal re-read settles; every other
 *  reply releases the action (the host refuses a real conflict itself). */
export function recoveryReplyUiState(outcome: RecoveryReplyOutcome): {
  busy: boolean;
  notice: string | null;
  canRetry: boolean;
} {
  if (outcome.timedOut) {
    return { busy: true, notice: RECOVERY_STILL_RUNNING_MESSAGE, canRetry: false };
  }
  return { busy: false, notice: null, canRetry: !outcome.success };
}

/**
 * One reply -> one honest outcome. Success requires a proven status, the
 * read-back proof AND a settled journal (cleared or none); every refusal,
 * failure, timeout, journal change and profile change is a non-success.
 */
export function recoveryReplyOutcome(
  reply: RecoveryTransactionReply | null | undefined,
): RecoveryReplyOutcome {
  if (!reply || typeof reply !== 'object') {
    return {
      success: false, tone: 'error', title: 'Recovery failed',
      message: 'The recovery host returned no decision.',
      keepJournal: true, timedOut: false,
    };
  }
  const journalSettled = reply.journal === 'cleared' || reply.journal === 'none';
  const coreResidual = coreOffsetResidual(reply);
  if (PROVEN_STATUSES.has(reply.status) && reply.readBackProven === true
    && journalSettled && coreResidual === null) {
    return {
      success: true, tone: 'success', title: 'Recovery complete',
      message: reply.status === 'stock-proven-profile-cleared'
        ? 'Profile deactivated and settings reset.'
        : 'Settings reset to defaults.',
      keepJournal: false, timedOut: false,
    };
  }
  if (PROVEN_STATUSES.has(reply.status) && coreResidual !== null) {
    // The host claimed a proven stock, but its own read-back still shows the
    // core offset recovery had to clear: never toast success for that.
    return {
      success: false, tone: 'error', title: 'Recovery failed',
      message: `The recovery reported success, but the core frequency offset is still ${coreResidual} MHz. Retry the reset.`,
      keepJournal: reply.journal !== 'cleared', timedOut: false,
    };
  }
  if (reply.status === 'timeout') {
    return {
      success: false, tone: 'info', title: RECOVERY_STILL_RUNNING_MESSAGE,
      message: reply.message || 'The host is still finishing the recovery; do not retry.',
      keepJournal: true, timedOut: true,
    };
  }
  return {
    success: false, tone: 'error', title: 'Recovery failed',
    message: reply.message || 'The recovery did not complete.',
    keepJournal: reply.journal !== 'cleared', timedOut: false,
  };
}
