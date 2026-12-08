// Arc Power - one-click driver rollback helpers (pure, DOM-free).
//
// DriverMonitor records a transition whenever the installed driver version
// changes. Both backends persist/return the rows keyed by dedupeKey:
//   { deviceKey, previous:{driverVersion,driverDate},
//     current:{driverVersion,driverDate}, observedAt, dedupeKey }
// The renderer only offers a downgrade to a version it actually observed on
// this GPU, and only through the normal Intel installer path.

import { decodeDriverVersion } from './driver.ts';
import { compareDriverVersions } from './intel-driver-updates.ts';

export interface DriverVersionTransition {
  deviceKey: string;
  previous: { driverVersion: string; driverDate: string | null };
  current: { driverVersion: string; driverDate: string | null };
  observedAt: number;
  dedupeKey?: string;
}

function driverDate(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
}

function transitionRow(value: unknown): DriverVersionTransition | null {
  if (!value || typeof value !== 'object') return null;
  const row = value as Record<string, unknown>;
  const deviceKey = row.deviceKey;
  if (typeof deviceKey !== 'string' || deviceKey.length === 0) return null;
  const previous = row.previous;
  const current = row.current;
  if (!previous || typeof previous !== 'object' || !current || typeof current !== 'object') return null;
  const previousVersion = (previous as Record<string, unknown>).driverVersion;
  const currentVersion = (current as Record<string, unknown>).driverVersion;
  if (typeof previousVersion !== 'string' || previousVersion.length === 0) return null;
  if (typeof currentVersion !== 'string' || currentVersion.length === 0) return null;
  // DriverMonitor stores whatever the device inventory reports, which is the
  // IGCL hex uint64 in native runs. Decode both sides so the comparison with
  // the renderer's dotted installed version (and Intel's catalogue) works.
  const decodedPrevious = decodeDriverVersion(previousVersion);
  const decodedCurrent = decodeDriverVersion(currentVersion);
  if (!decodedPrevious || !decodedCurrent) return null;
  const observedAt = row.observedAt;
  if (typeof observedAt !== 'number' || !Number.isFinite(observedAt)) return null;
  return {
    deviceKey,
    previous: {
      driverVersion: decodedPrevious,
      driverDate: driverDate((previous as Record<string, unknown>).driverDate),
    },
    current: {
      driverVersion: decodedCurrent,
      driverDate: driverDate((current as Record<string, unknown>).driverDate),
    },
    observedAt,
    ...(typeof row.dedupeKey === 'string' ? { dedupeKey: row.dedupeKey } : {}),
  };
}

/**
 * Read transition rows from a driverMonitorStatus/driverMonitorCheck reply.
 * An array is accepted directly; the backends currently send an object keyed
 * by dedupeKey, so its values are used. Malformed rows are dropped.
 */
export function parseDriverTransitions(value: unknown): DriverVersionTransition[] {
  if (Array.isArray(value)) {
    return value.map(transitionRow).filter((row): row is DriverVersionTransition => row !== null);
  }
  if (!value || typeof value !== 'object') return [];
  const transitions = (value as Record<string, unknown>).transitions;
  const rows = Array.isArray(transitions)
    ? transitions
    : transitions && typeof transitions === 'object'
      ? Object.values(transitions as Record<string, unknown>)
      : [];
  return rows.map(transitionRow).filter((row): row is DriverVersionTransition => row !== null);
}

/**
 * The version this GPU actually downgraded from most recently, when the
 * installed version equals the recorded transition's current version and the
 * previous version is strictly older. Ties keep the later array entry.
 */
export function rollbackTargetFor(
  transitions: readonly DriverVersionTransition[],
  deviceKey: string,
  installed: string,
): { version: string; driverDate: string | null } | null {
  if (typeof deviceKey !== 'string' || deviceKey.length === 0) return null;
  let best: DriverVersionTransition | null = null;
  for (const transition of transitions) {
    if (transition.deviceKey !== deviceKey) continue;
    if (transition.current.driverVersion !== installed) continue;
    if (compareDriverVersions(transition.previous.driverVersion, installed) !== -1) continue;
    if (!best || transition.observedAt >= best.observedAt) best = transition;
  }
  return best
    ? { version: best.previous.driverVersion, driverDate: best.previous.driverDate }
    : null;
}

/** Newest catalogue version strictly older than the installed one. */
export function catalogRollbackTarget(installed: string, versions: readonly string[]): string | null {
  let best: string | null = null;
  for (const version of versions) {
    if (typeof version !== 'string') continue;
    if (compareDriverVersions(version, installed) !== -1) continue;
    if (best === null || compareDriverVersions(version, best) === 1) best = version;
  }
  return best;
}

/** A rollback is only offered when the target is strictly older and orderable. */
export function shouldOfferRollback(
  installed: string,
  target: string | { version: string } | null | undefined,
): boolean {
  if (target === null || target === undefined) return false;
  const version = typeof target === 'string' ? target : target.version;
  return compareDriverVersions(version, installed) === -1;
}
