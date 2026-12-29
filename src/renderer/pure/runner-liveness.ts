import type { StabilityLivenessAck, StabilityLivenessAckResult, StabilityLivenessChallenge } from '../arcpower.d.ts';

type Lease = { runId: string; generation: number };
type Status = { runId: string; runnerLease?: Lease | null; livenessChallenge?: StabilityLivenessChallenge | null };

/** Only the renderer that started the run may answer for its lease. A push can
 * race the start response, so hold it briefly until that response proves ownership. */
export function createRunnerLiveness(
  send: (ack: StabilityLivenessAck) => Promise<StabilityLivenessAckResult>,
  onFailure: (reason: string) => void,
  now: () => number = Date.now,
) {
  let lease: Lease | null = null;
  let starting = false;
  let buffered: Status | null = null;
  let closed = false;
  const answered = new Set<string>();

  function observe(status: Status): void {
    const challenge = status.livenessChallenge;
    if (closed || !challenge) return;
    if (starting) { buffered = status; return; }
    if (!lease || status.runId !== lease.runId || challenge.runId !== lease.runId
      || challenge.generation !== lease.generation || !challenge.challengeId) return;
    const key = JSON.stringify([challenge.runId, challenge.generation, challenge.challengeId]);
    if (answered.has(key)) return;
    answered.add(key);
    if (!Number.isFinite(challenge.issuedAtMs) || !Number.isFinite(challenge.deadlineMs)
      || challenge.deadlineMs <= 0 || now() >= challenge.issuedAtMs + challenge.deadlineMs) {
      onFailure('expired');
      return;
    }
    const ack = { challengeId: challenge.challengeId, runId: challenge.runId, generation: challenge.generation };
    // Send synchronously on the push, not on the two-second polling loop.
    try {
      void send(ack).then((result) => {
        if (!closed && !result.accepted) onFailure(result.reason ?? 'rejected');
      }).catch(() => { if (!closed) onFailure('unavailable'); });
    } catch {
      if (!closed) onFailure('unavailable');
    }
  }

  return {
    beginStart(): void { starting = true; lease = null; buffered = null; },
    adopt(status: Status): void {
      starting = false;
      const candidate = status.runnerLease;
      lease = candidate && candidate.runId === status.runId && Number.isSafeInteger(candidate.generation)
        && candidate.generation > 0 ? candidate : null;
      const pending = buffered;
      buffered = null;
      if (pending) observe(pending);
      observe(status);
    },
    observe,
    close(): void { closed = true; lease = null; buffered = null; },
  };
}
