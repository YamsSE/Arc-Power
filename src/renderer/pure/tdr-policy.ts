// The renderer-side TDR policy gate (Phase 3, spec A3).
//
// The host owns every fact and every threshold: it publishes
// `{state, code, rebootPending, effective, observed, reasons, detail}` and this
// module only turns that verdict into the decision a long-run start needs. No
// numeric comparison and no duplicated host reason text lives here, so the rule
// matrix stays in `src-tauri/src/backend/tdr_policy.rs` (the shared golden
// fixture drives both sides).
import type { StabilityTdrPolicy } from '../types.ts';

/** The consented registry entry whose revert restores the TDR delay. */
export const TDR_REVERT_ENTRY_ID = 'tdr-delay';

export type TdrGate = {
  /** The start must not run. */
  blocked: boolean;
  /** A reboot is needed before the verdict can clear, even after a revert. */
  restartRequired: boolean;
  /** The host code when it published one; null only for a safe policy. */
  code: string | null;
  /** One-line title for the inline panel. */
  headline: string;
  /** The host's own detail text (never rewritten here). */
  detail: string;
  /** Offer the `tdr-delay` revert button. */
  offerRevert: boolean;
};

/** Bare confirmation after a verified revert. The restart claim, when one is
 *  justified, comes from the resolved gate's `restartRequired` and the
 *  state-neutral restart note — never from this line. */
export const TDR_REVERT_WRITTEN = 'Revert written.';

/** The restart line shown for any pending TDR change. State-neutral: a revert
 *  and an outside edit both need the same restart, so the note never claims a
 *  specific value or direction. */
export const TDR_RESTART_NOTE =
  'Restart Windows to apply the TDR policy change — the current boot still uses its boot-time TDR policy.';

/**
 * Shown when the host publishes no verdict at all (Electron/mock dev broker).
 * This is a note, never a "safe" claim: the gate cannot confirm the timeout.
 */
export const TDR_DEV_UNKNOWN_NOTE =
  'TDR policy unknown (dev build): this host publishes no TDR verdict, so the safe GPU timeout cannot be confirmed.';

export const TDR_UNSAFE_HEADLINE = 'TDR policy unsafe';
export const TDR_UNKNOWN_HEADLINE = 'TDR policy unknown';
export const TDR_RESTART_HEADLINE = 'Restart Windows to apply the TDR change';
export const TDR_SAFE_HEADLINE = 'TDR policy safe';

function unknownGate(code: string | null, detail: string): TdrGate {
  return {
    blocked: true,
    restartRequired: false,
    code: code ?? 'tdr-policy-unknown',
    headline: TDR_UNKNOWN_HEADLINE,
    detail,
    offerRevert: false,
  };
}

/**
 * Decide the run gate from the host verdict.
 *
 * * `safe` with nothing pending: the start may run.
 * * `unsafe`: blocked. The current boot can reset the GPU mid-run.
 * * safe but `rebootPending`: blocked with `restartRequired`, because the live
 *   registry edit (or revert) is not the policy in force yet.
 * * `unknown` (or no verdict): blocked. Absence is never reported as safe.
 */
export function tdrPolicyGate(policy: StabilityTdrPolicy | null | undefined): TdrGate {
  if (!policy) {
    return unknownGate(
      'tdr-policy-unknown',
      'The host did not report a TDR policy verdict; long-run tuning stays blocked until it can be assessed.',
    );
  }
  const code = typeof policy.code === 'string' && policy.code.length > 0 ? policy.code : null;
  const detail = typeof policy.detail === 'string' ? policy.detail : '';
  const state = typeof policy.state === 'string' ? policy.state : 'unknown';
  const rebootPending = policy.rebootPending === true;

  if (state === 'safe' && !rebootPending) {
    return {
      blocked: false,
      restartRequired: false,
      code,
      headline: TDR_SAFE_HEADLINE,
      detail,
      offerRevert: false,
    };
  }
  if (state !== 'safe' && state !== 'unsafe') {
    return unknownGate(code, detail || 'The TDR policy could not be assessed.');
  }
  if (!rebootPending) {
    return {
      blocked: true,
      restartRequired: false,
      code: code ?? 'tdr-policy-unsafe',
      headline: TDR_UNSAFE_HEADLINE,
      detail,
      offerRevert: true,
    };
  }
  // A pending change blocks even a safe effective policy: the next boot loads
  // the live registry, and the current boot cannot clear the difference.
  return {
    blocked: true,
    restartRequired: true,
    code: code ?? (state === 'unsafe' ? 'tdr-policy-unsafe' : 'tdr-reboot-pending'),
    headline: state === 'unsafe' ? TDR_UNSAFE_HEADLINE : TDR_RESTART_HEADLINE,
    detail,
    offerRevert: true,
  };
}

/**
 * Re-decide the gate after a verified `tdr-delay` revert, from a FRESH host
 * verdict.
 *
 * A revert only rewrites the live registry, so the usual outcome is "still
 * blocked, reboot pending". But when the tweak was applied mid-session and
 * never became boot-effective, the re-read verdict is already
 * `state:'safe', rebootPending:false`: no reboot is needed and forcing one
 * would state a false "~60 s" claim about the current boot. An unreadable
 * catalog still fails closed (the pre-revert verdict, blocked with a restart).
 */
export function tdrGateAfterRevert(
  fresh: StabilityTdrPolicy | null | undefined,
  previous: TdrGate | null,
): TdrGate {
  if (!fresh) {
    const base = previous ?? tdrPolicyGate(null);
    return { ...base, blocked: true, restartRequired: true, offerRevert: false };
  }
  const decided = tdrPolicyGate(fresh);
  // Fully safe with nothing pending: the revert restored the boot-safe policy.
  if (!decided.blocked) return decided;
  // Every remaining verdict stays blocked. A reboot only changes the effective
  // policy when the verdict says the boot policy is unsafe (or a change is
  // already pending); an unknown verdict is blocked but makes no reboot claim.
  const needsRestart = fresh.rebootPending === true || fresh.state === 'unsafe';
  return { ...decided, blocked: true, restartRequired: needsRestart, offerRevert: false };
}

/** One painted line of the blocked panel. */
export type TdrGateLine = {
  kind: 'headline' | 'detail' | 'revert' | 'restart';
  text: string;
  /** Rendered with `role="status"` (an action result, not the diagnosis). */
  status: boolean;
};

/**
 * The exact lines the blocked panel paints, derived only from the RESOLVED
 * gate. A revert can never add a restart or timeout claim of its own:
 *
 * * `unknown` (no `restartRequired`) gets no restart line at all;
 * * safe-but-pending gets the state-neutral restart note, never "~60 s";
 * * `revertDone` only adds the bare `Revert written.` status line.
 */
export function tdrGateLines(decided: TdrGate, revertDone = false): TdrGateLine[] {
  const lines: TdrGateLine[] = [
    { kind: 'headline', text: decided.headline, status: false },
    { kind: 'detail', text: decided.detail || decided.headline, status: false },
  ];
  if (revertDone) lines.push({ kind: 'revert', text: TDR_REVERT_WRITTEN, status: true });
  if (decided.restartRequired) lines.push({ kind: 'restart', text: TDR_RESTART_NOTE, status: false });
  return lines;
}

/** The apply reply subset this module needs (the host returns much more). */
export type TdrRevertApplyReply = { ok?: boolean; message?: string } | null | undefined;

export type TdrRevertResult =
  /** The gate attempt that started this revert no longer owns the panel. */
  | { state: 'stale' }
  | { state: 'failed'; message: string }
  | { state: 'unblocked'; gate: TdrGate; policy: StabilityTdrPolicy }
  | { state: 'blocked'; gate: TdrGate; policy: StabilityTdrPolicy | null };

export interface TdrRevertOptions {
  /** The consented registry entry to revert. */
  entryId: string;
  /** The gate that owned the panel when the revert started. */
  previous: TdrGate | null;
  /**
   * True only while the attempt that started this revert still owns the gate.
   * Checked after every await so a cancelled attempt's rate-delayed reply can
   * never unblock (or repaint) a newer attempt.
   */
  isCurrent: () => boolean;
  revert: (entryId: string) => Promise<TdrRevertApplyReply>;
  /** Re-read the host verdict; a throw is treated as "could not assess". */
  readPolicy: () => Promise<StabilityTdrPolicy | null>;
  /** Shown when the host refuses without a message of its own. */
  failureMessage?: string;
}

/**
 * Run one `tdr-delay` revert under attempt ownership.
 *
 * Both awaits are followed by an `isCurrent()` check BEFORE any result is
 * produced, so a stale completion is reported as `stale` and the caller
 * changes nothing. The caller must capture its own attempt token, gate and
 * pending resolver before calling this.
 */
export async function runTdrRevert(options: TdrRevertOptions): Promise<TdrRevertResult> {
  const result = await options.revert(options.entryId);
  if (!options.isCurrent()) return { state: 'stale' };
  if (result?.ok !== true) {
    return {
      state: 'failed',
      message: result?.message
        ?? options.failureMessage
        ?? 'The TDR delay revert did not verify; the gate stays blocked.',
    };
  }
  let fresh: StabilityTdrPolicy | null = null;
  try {
    fresh = await options.readPolicy();
  } catch {
    // Could not re-read: fail closed on the pre-revert verdict.
    fresh = null;
  }
  if (!options.isCurrent()) return { state: 'stale' };
  const gate = tdrGateAfterRevert(fresh, options.previous);
  if (!gate.blocked) return { state: 'unblocked', gate, policy: fresh as StabilityTdrPolicy };
  return { state: 'blocked', gate, policy: fresh };
}

// ---- Modal-level gate state ------------------------------------------------

/**
 * Mutable state the Auto Tuning modal paints, owned per gate attempt.
 *
 * The modal has no other gate variables: every mutation goes through the
 * helpers below, and each one checks the attempt token BEFORE touching state,
 * so a stale apply/catalog/rejection can never repaint or unblock a newer
 * attempt.
 */
export type TdrGateAttemptState = {
  /** The current attempt token. Every start, settle and cancel moves it. */
  attempt: number;
  gate: TdrGate | null;
  error: string | null;
  revertDone: boolean;
  lastVerdict: StabilityTdrPolicy | null;
  /** The attempt whose revert is in flight, or null. */
  revertInFlight: number | null;
};

export function createTdrGateAttemptState(): TdrGateAttemptState {
  return {
    attempt: 0,
    gate: null,
    error: null,
    revertDone: false,
    lastVerdict: null,
    revertInFlight: null,
  };
}

/** Start a new attempt: invalidates every revert still in flight. */
export function beginTdrGateAttempt(state: TdrGateAttemptState): void {
  state.attempt += 1;
  state.gate = null;
  state.error = null;
  state.revertDone = false;
}

/** Settle the current attempt (Proceed/Cancel/close). */
export function settleTdrGateAttempt(state: TdrGateAttemptState): void {
  state.attempt += 1;
  state.gate = null;
}

/** The exact panel lines for the current state ([] when no gate is shown). */
export function tdrGatePanelLines(state: TdrGateAttemptState): TdrGateLine[] {
  return state.gate ? tdrGateLines(state.gate, state.revertDone) : [];
}

export type TdrGateRevertOutcome = 'stale' | 'failed' | 'unblocked' | 'blocked';

export interface TdrGateRevertOptions {
  entryId: string;
  revert: (entryId: string) => Promise<TdrRevertApplyReply>;
  readPolicy: () => Promise<StabilityTdrPolicy | null>;
  /**
   * Called ONLY when this attempt still owns the gate and the fresh verdict is
   * fully safe. The modal resolves the pending start resolver it captured
   * before the first await.
   */
  onUnblock: () => void;
  failureMessage?: string;
}

/**
 * Run one revert against the modal's gate state.
 *
 * Ownership is re-checked immediately after the outer await AND in the catch
 * before ANY mutation, so a stale rejection (and its message) or a stale
 * catalog result leaves the newer attempt's gate, error, verdict and panel
 * exactly as they were.
 */
export async function runTdrGateRevert(
  state: TdrGateAttemptState,
  options: TdrGateRevertOptions,
): Promise<TdrGateRevertOutcome> {
  const attempt = state.attempt;
  if (!state.gate || state.revertInFlight === attempt) return 'stale';
  state.revertInFlight = attempt;
  state.error = null;
  const previous = state.gate;
  try {
    const outcome = await runTdrRevert({
      entryId: options.entryId,
      previous,
      isCurrent: () => attempt === state.attempt,
      revert: options.revert,
      readPolicy: options.readPolicy,
      failureMessage: options.failureMessage,
    });
    // The helper checked ownership before resolving; re-check here because a
    // cancel or a new attempt can land in the gap before this continuation.
    if (attempt !== state.attempt) return 'stale';
    if (outcome.state === 'stale') return 'stale';
    if (outcome.state === 'failed') {
      state.error = outcome.message;
      return 'failed';
    }
    if (outcome.policy) state.lastVerdict = outcome.policy;
    if (outcome.state === 'unblocked') {
      state.gate = null;
      state.revertDone = false;
      options.onUnblock();
      return 'unblocked';
    }
    state.gate = outcome.gate;
    state.revertDone = true;
    return 'blocked';
  } catch (caught) {
    // A stale rejection must not write its message into a newer panel.
    if (attempt !== state.attempt) return 'stale';
    state.error = caught instanceof Error ? caught.message : String(caught);
    return 'failed';
  } finally {
    if (state.revertInFlight === attempt) state.revertInFlight = null;
  }
}
