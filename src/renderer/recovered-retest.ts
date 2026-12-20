import type {
  RecoveredRetestStatus, RenderProcessRestartedPayload,
  StartRecoveredRetestRequest, StartRecoveredRetestResult,
} from './arcpower.d.ts';

/** The one action the recovered-retest status may offer. */
export const RECOVERED_RETEST_LABEL = 'Re-test recovered settings';

/**
 * What the user agrees to before a retest.
 *
 * The candidate is HISTORICAL: it is re-applied as it was recorded and then
 * tested again. Nothing here claims it matches the card right now, and the
 * failure path is a best effort to restore what was captured just before.
 */
export const RECOVERED_RETEST_CONFIRM =
  'Re-apply the recovered candidate and run a new test on it?\n\n'
  + 'The candidate is an UNVERIFIED HISTORICAL setting from an earlier run; it has not been checked against the current GPU state. '
  + 'If the test passes, the candidate is kept. If it fails, Arc Power will try to restore the settings captured just before this retest; '
  + 'a restore that cannot be verified leaves tuning blocked.';

export interface RecoveredRetestAction {
  label: string;
  run: () => void | Promise<void>;
}

export interface RecoveredRetestNotice {
  message: string;
  /** Present only for a host-available offer. */
  action?: RecoveredRetestAction;
}

/** A notice asks the host again; it is never evidence that a candidate exists. */
export function recoveredRetestMessage(status: RecoveredRetestStatus): string {
  switch (status.state) {
    case 'available': return 'Recovered settings are ready to re-apply and test. The saved candidate is applied again and validated by a new test.';
    case 'blocked':
      switch (status.reason) {
        case 'recovery_pending': return 'Retesting is blocked while recovery is pending.';
        case 'authority_unproven': return 'Retesting is blocked because recovery authority could not be established.';
        case 'reconciliation_required': return 'Retesting is blocked until recovery is reconciled.';
        case 'device_unavailable': return 'Retesting is blocked because the device is unavailable.';
      }
      return 'Retesting is blocked until the host proves every safety gate.';
    case 'unavailable':
      switch (status.reason) {
        case 'no_proven_candidate': return 'No proven settings are available for retesting.';
        case 'not_supported': return 'Retesting recovered settings is not supported yet.';
      }
      break;
    case 'consumed': return 'The recovered settings retest is no longer available.';
    case 'stale': return 'Recovered settings information is out of date.';
    case 'committed': return 'The recovered settings test passed; the candidate was kept.';
    case 'restored': return 'The recovered settings test did not keep the candidate; the previous settings were restored and verified.';
    case 'in_progress': return 'The recovered settings test is running.';
    case 'recovery_blocked':
      return status.reason === 'restore_verified_pending_clear'
        ? 'The previous settings were restored and verified; the recovery record is still being cleared.'
        : 'The recovered settings test did not finish; recovery is still pending.';
  }
  return 'Recovered settings status is unavailable.';
}

/** The legacy notice: a message only, never an action. */
export function createRecoveredRetestNotice(
  read: () => Promise<RecoveredRetestStatus>,
  render: (message: string) => void,
) {
  let generation = 0;
  return async (payload?: RenderProcessRestartedPayload): Promise<void> => {
    if (payload && !validNoticePayload(payload)) return;
    const current = ++generation;
    try {
      const status = await read();
      const silentUnsupportedStartup = !payload && status.state === 'unavailable' && status.reason === 'not_supported';
      if (current === generation && !silentUnsupportedStartup) render(recoveredRetestMessage(status));
    } catch {
      if (current === generation) render('Recovered settings status could not be read.');
    }
  };
}

function validNoticePayload(payload: RenderProcessRestartedPayload): boolean {
  return (typeof payload.takeover === 'string' && typeof payload.settled === 'boolean')
    || Boolean(payload.recovery && payload.interruptedRun);
}

export interface RecoveredRetestFlowDeps {
  read: () => Promise<RecoveredRetestStatus>;
  start: (request: StartRecoveredRetestRequest) => Promise<StartRecoveredRetestResult>;
  render: (notice: RecoveredRetestNotice) => void;
  /** The user's confirmation; absent means no extra prompt. */
  confirm?: (message: string) => boolean | Promise<boolean>;
  /** Bounded refresh while the host reports a running phase. */
  schedule?: (run: () => void, delayMs: number) => void;
  pollMs?: number;
  pollBudget?: number;
}

/**
 * The recovered-retest status flow.
 *
 * One host read owns each generation: a later refresh (restart notice, start,
 * stale rejection, settlement poll) invalidates an earlier reply, so a slow
 * answer can never re-offer a superseded offer. The action is present ONLY for
 * a host-available offer and sends only its opaque offerId/revision; the host
 * re-derives the device and tuple. A click is claimed before the confirmation
 * await, so a duplicate click is inert.
 */
export function createRecoveredRetestFlow(deps: RecoveredRetestFlowDeps) {
  let generation = 0;
  let pending = false;
  let offered: StartRecoveredRetestRequest | null = null;
  let polls = 0;
  const delay = deps.pollMs ?? 2000;
  const budget = deps.pollBudget ?? 900;
  const schedule = deps.schedule ?? ((run, delayMs) => { setTimeout(run, delayMs); });
  const matches = (request: StartRecoveredRetestRequest): boolean => offered !== null
    && offered.offerId === request.offerId && offered.revision === request.revision;

  const refresh = async (payload?: RenderProcessRestartedPayload): Promise<void> => {
    if (payload && !validNoticePayload(payload)) return;
    const current = ++generation;
    let status: RecoveredRetestStatus;
    try {
      status = await deps.read();
    } catch {
      if (current === generation) deps.render({ message: 'Recovered settings status could not be read.' });
      return;
    }
    // A stale async reply changes nothing: a newer refresh owns the surface.
    if (current !== generation) return;
    offered = status.state === 'available' ? { offerId: status.offerId, revision: status.revision } : null;
    const silentUnsupportedStartup = !payload && status.state === 'unavailable' && status.reason === 'not_supported';
    if (offered !== null) {
      const request = offered;
      deps.render({
        message: recoveredRetestMessage(status),
        action: { label: RECOVERED_RETEST_LABEL, run: () => start(request) },
      });
    } else if (!silentUnsupportedStartup) {
      deps.render({ message: recoveredRetestMessage(status) });
    }
    // A running host phase is refreshed until it settles; a reload maps the
    // same durable phase to the same state.
    if (status.state === 'in_progress' && polls < budget) {
      polls += 1;
      schedule(() => { if (current === generation) void refresh(); }, delay);
    } else {
      polls = 0;
    }
  };

  const start = async (request: StartRecoveredRetestRequest): Promise<void> => {
    if (pending) return;
    if (!matches(request)) { await refresh(); return; }
    // Claim before the confirmation await so a second click is inert.
    pending = true;
    try {
      if (deps.confirm && !(await deps.confirm(RECOVERED_RETEST_CONFIRM))) return;
      // The offer can be superseded while the confirmation is open.
      if (!matches(request)) { await refresh(); return; }
      let result: StartRecoveredRetestResult;
      try {
        result = await deps.start(request);
      } catch {
        deps.render({ message: 'The recovered settings test could not be started.' });
        return;
      }
      // No repeat submission until the host reports a state again.
      offered = null;
      deps.render({ message: result.outcome === 'started'
        ? 'The recovered settings test is running.'
        : recoveredRetestMessage(result.status) });
    } finally {
      pending = false;
    }
    // Refresh after a start, a rejection or a settlement.
    await refresh();
  };

  return refresh;
}
