import type { AutoOcBaseline } from '../auto-oc-runner.ts';
import { isValidNativeVfCurve, type VfCurvePoint } from './vf-curve.ts';
import type { ApplyResponse, VfCurveRange } from '../types.ts';
import { vfCurveWithinAdoption, vfProfileSaveSettings, vfRestoreMatches, VF_SEARCH_ADOPTION_MHZ, VF_SCAN_RESTORE_ORIGIN_TOLERANCE_V, type VfApplyResponse } from './vf-scan.ts';
import { autoOcStageSupported, type AutoOcCapsLike } from './auto-oc.ts';
import type { VfDiagnostic } from './vf-apply-outcome.ts';
import type { VfUndervoltStatus } from '../vf-undervolt-runner.ts';
import type { TuningTarget } from './auto-tuning-apply.ts';
import type { RunSnapshot } from '../components/auto-oc-apply-flyin.ts';

/** The exact profile payload used by the deferred VF apply. */
export function vfResultProfileSettings(snapshot: Pick<RunSnapshot, 'baseline' | 'units' | 'vfCurveDefault'>, target: TuningTarget) {
  const pl = typeof snapshot.baseline.powerLimitW === 'number' && Number.isFinite(snapshot.baseline.powerLimitW)
    ? snapshot.units.pl.toDisplay(snapshot.baseline.powerLimitW) : null;
  return vfProfileSaveSettings({ vfCurve: target.vfCurve ?? [], vfCurveStockReference: snapshot.vfCurveDefault ?? undefined,
    powerLimitW: pl ?? undefined, vramFreqOffsetGts: target.vramMhz ?? undefined },
    (watts) => snapshot.units.pl.toRaw(watts), (mhz) => snapshot.units.vram.toRaw(mhz));
}

export function baselineRequirements(caps: AutoOcCapsLike & { vfCurveRange?: unknown }, curve: VfCurvePoint[] | null | undefined, scalarOnly: boolean) {
  return { core: autoOcStageSupported(caps, 'core'), voltage: autoOcStageSupported(caps, 'voltage'),
    pl: autoOcStageSupported(caps, 'pl'), vram: autoOcStageSupported(caps, 'vram'),
    curve: !scalarOnly && (!!caps.vfCurveRange || curve != null) };
}

export function validResultCurve(curve: VfCurvePoint[] | null | undefined): curve is VfCurvePoint[] {
  return Array.isArray(curve) && curve.length >= 2 && curve.every((point, index) =>
    !!point && Number.isFinite(point.voltageV) && Number.isFinite(point.freqMhz)
    && (index === 0 || (point.voltageV > curve[index - 1].voltageV && point.freqMhz >= curve[index - 1].freqMhz)));
}

export function baselineCaptureComplete(baseline: AutoOcBaseline, required: {
  core: boolean; voltage: boolean; pl: boolean; vram: boolean; curve: boolean;
}): boolean {
  return (!required.core || Number.isFinite(baseline.gpuFreqOffsetMhz))
    && (!required.voltage || Number.isFinite(baseline.gpuVoltOffsetV))
    && (!required.pl || Number.isFinite(baseline.powerLimitW))
    && (!required.vram || Number.isFinite(baseline.vramFreqOffsetGts))
    && (!required.curve || validResultCurve(baseline.vfCurve));
}

export async function verifyResultRestore(restore: () => Promise<void>, verify: () => Promise<boolean>): Promise<boolean> {
  try { await restore(); return await verify() === true; } catch { return false; }
}

export type DeferredResult = { kind: 'success' } | { kind: 'write-error'; message: string; restored: boolean; profileActive: boolean; profileUnknown: boolean; postWriteMismatch?: boolean }
  | { kind: 'save-error'; message: string; profileActive: boolean; profileUnknown: boolean };

class VfPostWriteMismatch extends Error {}

/** Deferred write failures never auto-restore without host-side exclusion. */
export async function runDeferredResult(input: {
  apply: () => Promise<void>; save: () => Promise<void>; activate: () => Promise<void>;
  active: () => Promise<string | null>; onSaved?: () => void;
}): Promise<DeferredResult> {
  try { await input.apply(); } catch (error) {
    const active = await input.active().catch(() => undefined);
    const profileActive = active === undefined || active !== null;
    return { kind: 'write-error', message: error instanceof Error ? error.message : String(error),
      restored: false,
      ...(error instanceof VfPostWriteMismatch ? { postWriteMismatch: true } : {}),
      profileActive, profileUnknown: active === undefined };
  }
  try { await input.save(); await input.activate(); input.onSaved?.(); } catch (error) {
    const active = await input.active().catch(() => undefined);
    return { kind: 'save-error', message: error instanceof Error ? error.message : String(error),
      profileActive: active === undefined || active !== null, profileUnknown: active === undefined };
  }
  return { kind: 'success' };
}

export async function activateResultProfile(id: string, activate: () => Promise<{ message?: string | null }>,
  readActive: () => Promise<string | null>): Promise<void> {
  let activation = await activate();
  let active = await readActive().catch(() => null);
  if (active !== id) { activation = await activate(); active = await readActive().catch(() => null); }
  if (active !== id) throw new Error(activation?.message ?? 'The saved profile did not become active on this GPU.');
}

export function vfResultResponse(response: ApplyResponse): VfApplyResponse & {
  vfDiagnostic?: VfDiagnostic | null; cleanupPending?: boolean | null; deviceKey?: string | null; rollbackPresent?: boolean;
} {
  const per = response?.result?.perControl?.vfCurve;
  return { ok: response?.result?.ok === true && per?.ok === true,
    code: per?.errorCode ?? null, silentNoop: per?.silentNoop === true, readBackEqual: per?.readBackEqual === true,
    normalized: per?.normalized === true, readBackCurve: Array.isArray(per?.readBackCurve) ? per.readBackCurve : null,
    activationVerdict: per?.activationVerdict ?? null,
    topDeltaMhz: Number.isFinite(per?.topDeltaMhz) ? Number(per?.topDeltaMhz) : null,
    maxFrequencyDeltaMhz: Number.isFinite(per?.maxFrequencyDeltaMhz) ? Number(per?.maxFrequencyDeltaMhz) : null,
    searchAdmission: per?.searchAdmission === true, originDriftMv: Number.isFinite(per?.originDriftMv) ? Number(per?.originDriftMv) : null,
    driverAdjusted: per?.driverAdjusted === true, message: typeof per?.message === 'string' && per.message.length > 0 ? per.message : null,
    vfDiagnostic: per?.vfDiagnostic ?? null, cleanupPending: typeof per?.cleanupPending === 'boolean' ? per.cleanupPending : null,
    deviceKey: per?.deviceKey ?? null, rollbackPresent: per?.rollback != null };
}

export function applyVfResultStatus(status: VfUndervoltStatus, target: TuningTarget, selected: TuningTarget,
  kind: 'safe' | 'exact', claim: string): void {
  status.profileSaved = true; status.profileActivated = true;
  if (target.vfCurve) status.winner = target.vfCurve.map((point) => ({ ...point }));
  status.voltageDeltaMv = target.voltOffsetMv; status.winnerVramMhz = target.vramMhz;
  status.winnerTargetMv = target.voltOffsetMv === null ? null : Math.abs(target.voltOffsetMv);
  const adjusted = !!selected.vfCurve && !!target.vfCurve && selected.vfCurve.some((point, index) =>
    point.voltageV !== target.vfCurve?.[index]?.voltageV || point.freqMhz !== target.vfCurve?.[index]?.freqMhz);
  if (kind === 'safe' || adjusted) status.voltageMeasured = false;
  if (kind === 'safe') status.winnerNote = 'Applied one step safer than the tested rung; the safer tuple was not re-tested.';
  else if (adjusted) status.winnerNote = 'The driver adjusted the applied curve; this exact curve was not independently re-tested.';
  status.claim = claim;
}

type ResultResponse = VfApplyResponse & { cleanupPending?: boolean | null; vfDiagnostic?: { code?: string } | null; rollbackPresent?: boolean };

/** A refusal that provably came from the pre-write capture bracket: the host
 *  sent no setter, so there is no read-back curve, rollback, or cleanup to settle. */
function preWriteCaptureRefusal(result: ResultResponse): boolean {
  return result.ok !== true && result.code === 'readback-unstable'
    && result.readBackCurve === null && result.cleanupPending !== true && result.rollbackPresent !== true;
}

/** Use the stricter native normalized-curve shape proof for every point,
 * including frequency re-solves. This is intentionally stricter than LKG. */
function voltageWithinResultProof(requested: VfCurvePoint[], actual: VfCurvePoint[]): boolean {
  const shift = actual[0].voltageV - requested[0].voltageV;
  return Number.isFinite(shift) && Math.abs(shift) <= VF_SCAN_RESTORE_ORIGIN_TOLERANCE_V + 1e-9
    && requested.every((point, index) =>
      Math.abs((actual[index].voltageV - point.voltageV) - shift) <= 0.001 + 1e-9);
}

/** One result write, bounded by the native range and search-adoption policy. */
export async function applyVerifiedVfResult(input: {
  target: VfCurvePoint[]; baseline: VfCurvePoint[] | null | undefined; range: VfCurveRange;
  readLive: () => Promise<VfCurvePoint[] | null>;
  cleanupPending: () => boolean;
  write: (curve: VfCurvePoint[], previous: VfCurvePoint[]) => Promise<ResultResponse>;
}): Promise<VfCurvePoint[]> {
  const { target, baseline, range } = input;
  if (!isValidNativeVfCurve(target, range) || !isValidNativeVfCurve(baseline, range)) {
    throw new Error('The tuned VF curve or its captured baseline is invalid.');
  }
  if (input.cleanupPending()) throw new Error('VF cleanup is pending; verified stock recovery is required.');
  let live = await input.readLive();
  if (!isValidNativeVfCurve(live, range) || live.length !== target.length || baseline.length !== target.length) throw new Error('The live VF curve or baseline is unavailable, invalid, or has a different point count.');
  if (input.cleanupPending()) throw new Error('VF cleanup is pending; verified stock recovery is required.');
  // The Auto Tuning winner is a driver read-back captured at the run's voltage
  // origin; LIVE may since have re-solved that common origin. When the target
  // is the LIVE curve up to the documented origin drift (exact MHz, one common
  // origin within 150 mV, <= 1 mV residual), it is already applied: writing the
  // stale absolute coordinates would only displace the whole curve.
  if (vfRestoreMatches(live, target)) {
    return live.map((point) => ({ ...point }));
  }
  let result = await input.write(target, live);
  if (preWriteCaptureRefusal(result)) {
    // The host refused before its setter: two driver reads disagreed on the
    // VF capture. The driver re-solves the table's common voltage origin, so
    // one fresh capture is re-planned instead of dead-ending the result on
    // the same stale read. A refusal carrying a read-back or rollback is a
    // post-write failure and is never re-written here.
    live = await input.readLive();
    if (!isValidNativeVfCurve(live, range) || live.length !== target.length) {
      throw new Error('The live VF curve is unavailable or invalid after the driver changed it; nothing was written.');
    }
    if (input.cleanupPending()) throw new Error('VF cleanup is pending; verified stock recovery is required.');
    result = await input.write(target, live);
  }
  const readBack = result.readBackCurve;
  const searchAdopted = result.ok === true && result.driverAdjusted === true && result.searchAdmission === true;
  const validReadBack = isValidNativeVfCurve(readBack, range) && readBack.length === target.length;
  const topDelta = validReadBack ? Math.max(...readBack.map(p => p.freqMhz)) - Math.max(...target.map(p => p.freqMhz)) : Infinity;
  if (result.ok !== true || result.silentNoop === true || result.code === 'driver-noop'
    || result.cleanupPending === true || result.code === 'cleanup-pending'
    || result.vfDiagnostic?.code === 'VF_CLEANUP_PENDING' || input.cleanupPending()
    || result.activationVerdict === 'refused-upward' || result.code === 'readback-upward'
    || !validReadBack || topDelta > VF_SEARCH_ADOPTION_MHZ
    || (searchAdopted ? !Number.isFinite(result.topDeltaMhz) || result.topDeltaMhz! > VF_SEARCH_ADOPTION_MHZ
      : !vfCurveWithinAdoption(target, readBack) || !voltageWithinResultProof(target, readBack))) {
    const message = 'The driver did not verify the tuned VF curve' + (result.message ? ': ' + result.message : '.');
    if (!preWriteCaptureRefusal(result)) throw new VfPostWriteMismatch(message);
    throw new Error(message);
  }
  return readBack.map((point) => ({ ...point }));
}
