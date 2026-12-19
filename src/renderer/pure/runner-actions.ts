import type { ArcPowerApi, RunnerLease } from '../arcpower.d.ts';

type Actions = Pick<ArcPowerApi, 'stabilityRunCancel' | 'autoOcJournalClear'>;
type LeaseStatus = { runId: string; runnerLease?: RunnerLease | null };

/** Preserve host-issued window leases for the lifetime of a modal sweep. */
export function createRunnerActions(api: Actions, onStale: (message: string) => void) {
  const leases = new Map<string, RunnerLease>();
  let latest: RunnerLease | undefined;
  const staleNotice = 'The tuning run is stale or recovery has taken ownership. No action was accepted; wait for recovery before tuning again.';
  async function action<T>(operation: () => Promise<T>): Promise<T> {
    try { return await operation(); }
    catch (error) {
      if (String(error).includes('stale-run:')) onStale(staleNotice);
      throw error;
    }
  }
  return {
    reset(): void { leases.clear(); latest = undefined; },
    observe(status: LeaseStatus): void {
      const lease = status.runnerLease;
      if (!lease || lease.runId !== status.runId || !lease.runId
        || !Number.isSafeInteger(lease.generation) || lease.generation < 1) return;
      latest = { runId: lease.runId, generation: lease.generation };
      leases.set(lease.runId, latest);
    },
    cancel(runId: string): Promise<unknown> {
      const lease = leases.get(runId);
      return action(() => lease ? api.stabilityRunCancel(runId, { runnerLease: lease }) : api.stabilityRunCancel(runId));
    },
    clear(): Promise<unknown> {
      const lease = latest;
      return action(() => lease ? api.autoOcJournalClear({ runnerLease: lease }) : api.autoOcJournalClear());
    },
  };
}
