// Arc Power - the state slots the global GPU header renders from.
//
// The store notifies subscribers on every `set`, including the ~1.7 Hz
// telemetry pushes. Rebuilding the header for a sample it never reads is
// wasted DOM work, so the shell gates `GpuHeader.render()` on this list.
import type { AppState } from '../router.ts';

/** Keep in sync with the slots read by `GpuHeader.render` (components/header.ts). */
export const HEADER_STATE_SLOTS = [
  'devices',
  'deviceId',
  'noIntel',
  'osGpu',
  'sysinfo',
  'bootError',
  'health',
  'featuresets',
  'featuresetId',
] as const satisfies readonly (keyof AppState)[];

export function headerNeedsRender(changed: ReadonlySet<keyof AppState>): boolean {
  return HEADER_STATE_SLOTS.some((slot) => changed.has(slot));
}
