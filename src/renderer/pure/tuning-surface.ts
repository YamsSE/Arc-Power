// Shared, pure Tuning-surface exposure rules.
//
// The saved-profile editor must present exactly the controls Tuning exposes on
// the selected GPU. Keeping this predicate in one place prevents the two
// surfaces from drifting (notably the VF-curve view, which Tuning only shows
// on Battlemage devices with a writable VF control).

import { isBattlemageGpuName } from './hardware-icons.ts';
import type { Capabilities } from '../types.ts';

/** True when Tuning builds its Offset / VF-Curve view changer. */
export function tuningVfCurveSupported(
  caps: Pick<Capabilities, 'deviceName' | 'controls'> | null | undefined,
): boolean {
  return !!caps && isBattlemageGpuName(caps.deviceName) && caps.controls?.vfCurve === true;
}
