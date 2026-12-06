import type { Capabilities } from '../types.ts';

const CONTROLLABLE_FAN_MODE_FALLBACK = ['auto', 'curve', 'fixed'];

/**
 * Resolve fan modes consistently for editable surfaces. Some controllable
 * GPUs expose no mode bits but still accept the standard table/fixed setters;
 * never infer control support for a fanless or read-only device.
 */
export function effectiveFanModes(fan: Capabilities['fan'] | null | undefined): string[] {
  if (fan?.canControl !== true) return [];
  const modes = Array.isArray(fan.modes) ? fan.modes : [];
  return modes.length > 0 ? modes : [...CONTROLLABLE_FAN_MODE_FALLBACK];
}
