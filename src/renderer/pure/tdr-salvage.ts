// Arc Power - bounded post-TDR salvage (pure, DOM-free).
//
// A fatal TDR / device-removed event during a VRAM rung normally ends a run.
// The salvage path waits a minimum settle, verifies that the device and host
// actually recovered (device present, no recovery worker busy, TDR policy
// state known and safe), and only then lets the caller re-validate the PRIOR
// verified tuple. It never retries the failed rung and never claims stability
// for it.

import type { StabilityTdrPolicy } from '../types.ts';

/** Minimum settle after the fatal event before the first re-check. */
export const TDR_SALVAGE_SETTLE_MS = 5000;
/** How long recovery is polled before the salvage gives up. */
export const TDR_SALVAGE_RECOVERY_TIMEOUT_MS = 30000;
export const TDR_SALVAGE_POLL_MS = 1000;

/**
 * What the host observed about recovery. Every field is about the DEVICE or
 * the host's recovery worker - never about the rung that failed.
 */
export interface TdrRecoveryProbe {
  /** The device answers a live read again (present and enumerated). */
  devicePresent: boolean;
  /** The host's recovery worker still owns the device (reverting/recovering). */
  workerBusy: boolean;
  /** The TDR policy verdict last published by the host; null = unreadable. */
  tdrPolicy: StabilityTdrPolicy | null;
  /** The driver answers a settings read (responsive, not merely present). */
  settingsReadable?: boolean | null;
}

export type TdrRecoveryVerdict =
  | { state: 'recovered' }
  | { state: 'waiting'; reason: string }
  | { state: 'blocked'; reason: string };

/**
 * Decide whether the device/host recovered enough to retest.
 *
 * `waiting` means recovery is still in progress: the caller must NOT write or
 * retest. `blocked` means it will not become safe by waiting (unknown/unsafe
 * TDR policy, or no verification surface at all).
 */
export function classifyTdrRecovery(probe: TdrRecoveryProbe | null | undefined): TdrRecoveryVerdict {
  if (!probe) return { state: 'blocked', reason: 'the host cannot verify that the device recovered' };
  if (probe.workerBusy) return { state: 'waiting', reason: 'the recovery worker is still busy' };
  if (!probe.devicePresent) return { state: 'waiting', reason: 'the device has not returned' };
  if (probe.settingsReadable === false) return { state: 'waiting', reason: 'the driver settings are not readable yet' };
  const policy = probe.tdrPolicy;
  if (!policy || policy.state === 'unknown') return { state: 'blocked', reason: 'the TDR policy state is unknown' };
  if (policy.rebootPending) return { state: 'blocked', reason: 'the TDR policy needs a reboot' };
  if (policy.state !== 'safe') return { state: 'blocked', reason: 'the TDR policy is unsafe' };
  return { state: 'recovered' };
}

/**
 * Wait out the settle and then poll until recovery is proven, blocked, or the
 * deadline passes. Never writes anything: the probe is read-only.
 */
export async function awaitTdrRecovery(input: {
  probe: () => Promise<TdrRecoveryProbe | null>;
  sleep: (ms: number) => Promise<void>;
  now: () => number;
  isCancelled?: () => boolean;
  settleMs?: number;
  timeoutMs?: number;
  pollMs?: number;
}): Promise<{ recovered: boolean; reason: string | null }> {
  await input.sleep(input.settleMs ?? TDR_SALVAGE_SETTLE_MS);
  const deadline = input.now() + (input.timeoutMs ?? TDR_SALVAGE_RECOVERY_TIMEOUT_MS);
  let waiting: string | null = null;
  for (;;) {
    if (input.isCancelled?.()) return { recovered: false, reason: 'cancelled' };
    let probe: TdrRecoveryProbe | null = null;
    try { probe = await input.probe(); } catch { probe = null; }
    const verdict = classifyTdrRecovery(probe);
    if (verdict.state === 'recovered') return { recovered: true, reason: null };
    if (verdict.state === 'blocked') return { recovered: false, reason: verdict.reason };
    waiting = verdict.reason;
    if (input.now() >= deadline) {
      return { recovered: false, reason: 'timed out waiting for recovery: ' + (waiting ?? 'no state') };
    }
    await input.sleep(input.pollMs ?? TDR_SALVAGE_POLL_MS);
  }
}

/** The honest cap label: the failed rung is named as failed, never passed. */
export function tdrSalvageCapNote(input: { failedMhz: number; cappedMhz: number }): string {
  return 'Recovered after a TDR at ' + Math.round(input.failedMhz) + ' MHz; capped at the last verified '
    + Math.round(input.cappedMhz) + ' MHz. The failed rung is not a pass.';
}
