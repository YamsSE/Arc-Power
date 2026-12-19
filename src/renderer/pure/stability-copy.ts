// Arc Power - one name and one parameter line for the native stability
// workload.
//
// Monitoring's Stress Test dialog, Tuning's supervised test and Auto Tuning's
// final validation all call the SAME native workload (stabilityRunStart). They
// used three names and three parameter summaries. This module owns the single
// user-facing name and the compact duration · load · cadence line, so the
// entry points cannot drift apart.
//
// It never supplies a default: each caller passes the REAL request values it
// is about to send (or the status it got back), and an absent field is simply
// omitted from the line.

import type { StabilityLoadProfile } from '../types.ts';

/** The one user-facing name for the workload, at every entry point. */
export const STABILITY_TEST_NAME = 'Stability test';

export interface StabilityTestParams {
  durationSec?: number | null;
  loadProfile?: StabilityLoadProfile | null;
  cadenceMs?: number | null;
}

/** The load profile's display name (the Monitoring dropdown uses it too). */
export const STABILITY_LOAD_LABELS: Readonly<Record<StabilityLoadProfile, string>> = {
  soak: 'Soak',
  'curve-sweep': 'Curve sweep',
  autonomous: 'Autonomous (mixed load)',
};

export function stabilityLoadLabel(profile: StabilityLoadProfile | null | undefined): string | null {
  return profile ? STABILITY_LOAD_LABELS[profile] : null;
}

/** Whole seconds, the unit the duration field itself uses. */
export function stabilityDurationLabel(seconds: number | null | undefined): string | null {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0) return null;
  return Math.round(seconds) + ' s';
}

/** Milliseconds, the unit the sampling-interval field itself uses. */
export function stabilityCadenceLabel(cadenceMs: number | null | undefined): string | null {
  if (typeof cadenceMs !== 'number' || !Number.isFinite(cadenceMs) || cadenceMs <= 0) return null;
  return Math.round(cadenceMs) + ' ms';
}

/**
 * The compact parameter line, always in the same order and units:
 * duration · load · cadence. A field the caller did not provide is omitted -
 * no value is invented here.
 */
export function stabilityTestSummary(params: StabilityTestParams): string {
  return [
    stabilityDurationLabel(params.durationSec),
    stabilityLoadLabel(params.loadProfile),
    stabilityCadenceLabel(params.cadenceMs),
  ].filter((part): part is string => part !== null).join(' · ');
}
