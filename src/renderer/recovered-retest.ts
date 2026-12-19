import type { RecoveredRetestStatus, RenderProcessRestartedPayload } from './arcpower.d.ts';

/** A notice asks the host again; it is never evidence that a candidate exists. */
export function recoveredRetestMessage(status: RecoveredRetestStatus): string {
  switch (status.state) {
    case 'available': return 'Recovered settings require a new 60-second test after reapplying them. Retesting is not enabled yet.';
    case 'blocked':
      switch (status.reason) {
        case 'recovery_pending': return 'Retesting is blocked while recovery is pending.';
        case 'authority_unproven': return 'Retesting is blocked because recovery authority could not be established.';
        case 'reconciliation_required': return 'Retesting is blocked until recovery is reconciled.';
        case 'device_unavailable': return 'Retesting is blocked because the device is unavailable.';
      }
      break;
    case 'unavailable':
      switch (status.reason) {
        case 'no_proven_candidate': return 'No proven settings are available for retesting.';
        case 'not_supported': return 'Retesting recovered settings is not supported yet.';
      }
      break;
    case 'consumed': return 'The recovered settings retest is no longer available.';
    case 'stale': return 'Recovered settings information is out of date.';
  }
  return 'Recovered settings status is unavailable.';
}

export function createRecoveredRetestNotice(
  read: () => Promise<RecoveredRetestStatus>,
  render: (message: string) => void,
) {
  let generation = 0;
  return async (payload?: RenderProcessRestartedPayload): Promise<void> => {
    if (payload && !(typeof payload.takeover === 'string' && typeof payload.settled === 'boolean')
      && !(payload.recovery && payload.interruptedRun)) return;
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
