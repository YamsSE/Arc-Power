// Auto Tuning gate decisions (pure, DOM-free).
//
// Visibility deliberately ignores the build kind: the Tuning Controls entry
// renders in release, debug and mock hosts. The native `auto-oc-gate` payload
// only decides whether a LIVE staged sweep may run (elevation on a real host);
// a mock host is a labelled, write-free preview.
import type { AutoOcGate } from '../types.ts';

export interface AutoOcRunGateInput {
  /** Mock/preview host: the run is simulated and writes nothing. */
  preview: boolean;
  /** A blocking preflight refusal (unsupported hardware, busy sweep, non-stock ...). */
  refusal: { code: string } | null;
  /** The native gate's `enabled` decision (elevation on a real host). */
  gateEnabled: boolean;
  /** A native apply target was resolved for this adapter. */
  hasTarget: boolean;
}

/** The header entry point is present in every build kind. */
export function autoOcEntryVisible(gate: AutoOcGate | null): boolean {
  return gate !== null;
}

/** Whether the staged sweep's start control is enabled. */
export function autoOcLiveRunAllowed(input: AutoOcRunGateInput): boolean {
  if (input.refusal) return false;
  if (input.preview) return true;
  return input.gateEnabled && input.hasTarget;
}
