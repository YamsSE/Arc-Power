// VF-curve Auto Tuning runner (DOM-free orchestration).
//
// One Stability session covers the whole VF scan. The session is cumulative:
// every point and the final validation measure their TDR/artifact/WHEA/
// threshold deltas against a snapshot taken when that window starts. The
// journal is written before every VF setter (schema v2 with the vf block) so a
// crash leaves a recoverable record.
//
// The runner never writes a scalar control and a VF curve in the same apply.
// PL and the scalar voltage offset are pre-stages; every VF curve write is
// exactly { vfCurve, vfCurveBaseline }. The native VF writer requires zero
// core offsets, so a curve write is bracketed by offset 0 -> curve -> offset
// target before its window. Restores use a single absolute vfCurve key.

import {
  vfProfileSettings,
  vfRestoreMatches,
  vfScanBudget,
  buildVfTarget,
  selectVfScanPoints,
  vfScanPointCapMhz,
  VF_SCAN_ABORT_TEMP_C,
  VF_SCAN_BUDGET_SEC,
  VF_SCAN_CURVE_LIFT_V,
  VF_SCAN_FINAL_SOAK_SEC,
  VF_SCAN_SETTLE_SEC,
  VF_SCAN_STEP_SOAK_SEC,
  vfCurveLiftCopy,
  vfPointHealthHeadline,
  vfPointRetestLabel,
  vfModeRestoreVerdict,
  vfHealthVerdict,
  type VfApplyResponse,
} from './pure/vf-scan.ts';
import { isValidNativeVfCurve, matchesVfCurveReference, type VfCurvePoint } from './pure/vf-curve.ts';
import { vfVoltageLiftCurve } from './pure/vf-voltage.ts';
import { tuningFinishedCurve } from './pure/auto-tuning-copy.ts';
import {
  AUTO_OC_PL_SOAK_SEC,
  AUTO_OC_VRAM_SETTLE_SEC,
  AUTO_OC_VRAM_SOAK_SEC,
  planVramStage,
  vramSessionSeconds,
  vramValidationAttempts,
  vramValidationSessionSeconds,
  type AutoOcStageInput,
} from './pure/auto-oc.ts';
import type { Settings, VfCurveRange } from './types.ts';
import type { AutoOcBaseline } from './auto-oc-runner.ts';
import {
  vramNoStepHeadline, vramRowDetail, vramStepBackHeadline,
  type VramStepBackCause,
} from './pure/vram-copy.ts';

/** The VF plan: up to four frequency steps per selected point. */
export const VF_SCAN_MAX_STEPS_PER_POINT = 4;
/** The PL pre-stage window (the existing Auto Tuning PL window). */
export const VF_SCAN_PL_SOAK_SEC = AUTO_OC_PL_SOAK_SEC;
/** The continuous session leaves room for the scan budget, the final 60 s and startup. */
export const VF_SCAN_SESSION_SEC = VF_SCAN_BUDGET_SEC + VF_SCAN_FINAL_SOAK_SEC + 120;

export interface VfSessionSample {
  state?: 'running' | 'completed' | 'aborted' | null;
  outcome?: string | null;
  abortReason?: string | null;
  sampleCount?: number | null;
  artifactChecks?: number | null;
  tdrCount?: number | null;
  artifactErrorCount?: number | null;
  wheaErrorCount?: number | null;
  wheaBaselineErrorCount?: number | null;
  thresholdBreaches?: number | null;
  tempC?: number | null;
  gpuClockMhz?: number | null;
  vramClockMhz?: number | null;
  /** Read-only fault lane; an unavailable lane is "not verified". */
  sysman?: {
    available?: boolean | null;
    error?: string | null;
    requiresReset?: boolean | null;
    bdf?: string | null;
  } | null;
  driverFaultCount?: number | null;
}

export interface VfScanCapture {
  live: VfCurvePoint[];
  stock: VfCurvePoint[];
  range: VfCurveRange;
  /** Display-unit live, requested maximum and reported caps ceiling (W). */
  powerLimitW: number | null;
  powerLimitMaxW: number | null;
  powerLimitFallbackW: number | null;
  fanControl: boolean;
  fanMode: string | null;
  mode: 'stock' | 'advanced';
  targetMode: 'overclock';
  /** Raw VRAM capability/state; absent on older captures or unsupported GPUs. */
  vram?: AutoOcStageInput;
  /** Raw pre-sweep tuple used by the existing scalar restore path. */
  baseline: AutoOcBaseline;
  deviceKey: string;
  deviceName: string;
}

export interface VfScanJournalVf {
  pointIndex: number;
  pointVoltageV: number;
  targetFreqMhz: number;
  voltageTrialMv: number;
  step: number;
  stockCurve: VfCurvePoint[];
  restoreCurve: VfCurvePoint[];
  verifiedCurve: VfCurvePoint[];
}

export interface VfScanJournalEntry {
  phase: 'applying' | 'soaking' | 'step-back' | 'restoring' | 'completed';
  stage: 'pl' | 'voltage' | 'vf' | 'validate' | 'vram' | null;
  target: number | null;
  lastVerifiedMhz: number;
  vf?: VfScanJournalVf;
}

export interface VfScanRunApi {
  capture(): Promise<VfScanCapture>;
  journal(entry: VfScanJournalEntry): Promise<void>;
  clearJournal(): Promise<void>;
  /** Apply PL max in display watts; throws unless read-back verified. */
  applyPowerLimit(watts: number): Promise<void>;
  /** Display-unit live PL read-back (null when unavailable). */
  readPowerLimit(): Promise<number | null>;
  /** Exactly { vfCurve: curve, vfCurveBaseline: baseline }; returns the native vf result. */
  applyCurve(curve: VfCurvePoint[], baseline: VfCurvePoint[]): Promise<VfApplyResponse>;
  /** Exactly { vfCurve: curve } (absolute, no baseline); throws unless verified. */
  restoreCurve(curve: VfCurvePoint[]): Promise<void>;
  restoreBaseline(baseline: AutoOcBaseline): Promise<void>;
  verifyBaseline(baseline: AutoOcBaseline): Promise<boolean>;
  restoreMode(): Promise<void>;
  /** Set the OC mode and return the driver's mode. */
  setMode(mode: 'stock' | 'advanced'): Promise<'stock' | 'advanced'>;
  /** Save the profile and activate its mapping; returns both outcomes. */
  saveProfile(profile: Settings): Promise<{ saved: boolean; activated: boolean; status: string; message?: string }>;
  startStability(seconds: number): Promise<string>;
  pollStability(runId: string): Promise<VfSessionSample | null>;
  cancelStability(runId: string): Promise<void>;
  readCurve(): Promise<VfCurvePoint[] | null>;
  /** Apply the VRAM clock (display MHz), read-back verified; returns live MHz. */
  applyVram?(mhz: number): Promise<number | null>;
  /** The live VRAM clock in display MHz (null when unavailable). */
  readVram?(): Promise<number | null>;
  now(): number;
}

export interface VfScanRunOptions {
  isCancelled(): boolean;
  onStatus(status: VfScanStatus): void;
  sleep(ms: number): Promise<void>;
  /** Poll cadence for the session windows (default 1000 ms). */
  pollMs?: number;
  /** Test seam: override the P1 budget caps. */
  budget?: { maxSteps?: number; maxWrites?: number; maxSeconds?: number };
}

export type VfScanPhase = 'running' | 'restoring' | 'completed' | 'failed' | 'cancelled';
export type VfScanRowState = 'pending' | 'running' | 'passed' | 'applied' | 'held' | 'failed' | 'skipped';

export interface VfScanHealth {
  tdrCount: number;
  artifactErrorCount: number;
  wheaCount: number;
  thresholdBreaches: number;
}

export interface VfScanRow {
  kind: 'pl' | 'baseline' | 'voltage' | 'point' | 'validate' | 'vram';
  pointIndex: number | null;
  voltageV: number | null;
  /** Display W for PL, MHz for a point/validation target. */
  target: number | null;
  state: VfScanRowState;
  tempC: number | null;
  /** Informational session max clock for this row/step. */
  observedMhz: number | null;
  /** Effective frequency of the edited point in the adopted curve. */
  effectiveMhz?: number | null;
  /** Observed clock minus the stock baseline (informational only). */
  deltaMhz: number | null;
  /** Usable samples counted inside this row's window (null before it runs). */
  samples: number | null;
  /** Artifact-check delta observed inside this row's window. */
  artifactChecks: number | null;
  /** Voltage-offset phase requested/effective offset (mV). */
  requestedShiftMv?: number | null;
  effectiveShiftMv?: number | null;
  /** Optional row label for isolation validation attempts. */
  label?: string;
  /** Informational VRAM clock observed in the row and its stock delta. */
  observedMemMhz?: number | null;
  deltaMemMhz?: number | null;
  health: VfScanHealth;
  detail: string | null;
}

export interface VfScanStatus {
  phase: VfScanPhase;
  targetMode: 'overclock';
  rows: VfScanRow[];
  activeRow: number;
  profile: Settings | null;
  profileSaved: boolean;
  validated: boolean;
  /** The verified curve/PL were kept applied and the profile activated. */
  applied: boolean;
  /** The exact kept-tuple message from the validation isolation search. */
  keptMessage?: string | null;
  /** The final OC mode. */
  ocMode: 'stock' | 'advanced' | null;
  profileActivated: boolean;
  activationStatus: string | null;
  activationMessage: string | null;
  restored: boolean;
  journalCleared: boolean;
  modeRestored: boolean;
  /** Requested vs effective scalar voltage offset (mV). */
  voltageRequestedMv: number | null;
  voltageEffectiveMv: number | null;
  /** The confirmed VRAM clock kept by the run (display MHz). */
  vramEffectiveMhz: number | null;
  /** The stock VRAM clock captured before the stage. */
  vramStockMhz: number | null;
  /** At least one VRAM step passed; the combined 60 s validation follows. */
  vramValidated: boolean;
  restoreError: string | null;
  abortReason: string | null;
  failure: { kind: string; outcome: string; detail: string } | null;
  powerLimitW: number | null;
  /** Stock baseline clock/temp captured after PL, before any VF write. */
  baselineClockMhz: number | null;
  baselineTempC: number | null;
  finalCurve: VfCurvePoint[] | null;
  message: string;
  startedAt: number;
  endedAt: number | null;
}

const ZERO_HEALTH: VfScanHealth = { tdrCount: 0, artifactErrorCount: 0, wheaCount: 0, thresholdBreaches: 0 };

function cloneCurve(curve: readonly VfCurvePoint[]): VfCurvePoint[] {
  return curve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));
}

function cloneHealth(health: VfScanHealth): VfScanHealth {
  return { ...health };
}

function snapshot(status: VfScanStatus): VfScanStatus {
  return {
    ...status,
    rows: status.rows.map((row) => ({ ...row, health: cloneHealth(row.health) })),
    profile: status.profile
      ? {
        ...status.profile,
        ...(status.profile.vfCurve ? { vfCurve: cloneCurve(status.profile.vfCurve) } : {}),
        ...(status.profile.vfCurveStockReference ? { vfCurveStockReference: cloneCurve(status.profile.vfCurveStockReference) } : {}),
      }
      : null,
    finalCurve: status.finalCurve ? cloneCurve(status.finalCurve) : null,
  };
}

function healthDelta(latest: VfSessionSample, base: VfSessionSample | null): VfScanHealth {
  const delta = (value: number | null | undefined, baseline: number | null | undefined): number => {
    const current = Number(value ?? 0);
    const start = Number(baseline ?? 0);
    return Number.isFinite(current) && Number.isFinite(start) ? Math.max(0, current - start) : 0;
  };
  return {
    tdrCount: delta(latest.tdrCount, base?.tdrCount),
    artifactErrorCount: delta(latest.artifactErrorCount, base?.artifactErrorCount),
    wheaCount: delta(latest.wheaErrorCount, base?.wheaErrorCount),
    thresholdBreaches: delta(latest.thresholdBreaches, base?.thresholdBreaches),
  };
}

function healthHasErrors(health: VfScanHealth): boolean {
  return health.tdrCount > 0 || health.artifactErrorCount > 0 || health.wheaCount > 0;
}

function maxHealth(left: VfScanHealth, right: VfScanHealth): VfScanHealth {
  return {
    tdrCount: Math.max(left.tdrCount, right.tdrCount),
    artifactErrorCount: Math.max(left.artifactErrorCount, right.artifactErrorCount),
    wheaCount: Math.max(left.wheaCount, right.wheaCount),
    thresholdBreaches: Math.max(left.thresholdBreaches, right.thresholdBreaches),
  };
}

function captureError(capture: VfScanCapture | null | undefined): string | null {
  if (!capture) return 'The VF capture returned no curves.';
  if (!isValidNativeVfCurve(capture.stock, capture.range)) {
    return 'The driver STOCK VF curve is not a valid native table.';
  }
  if (!isValidNativeVfCurve(capture.live, capture.range)) {
    return 'The live VF curve is not a valid native table.';
  }
  if (capture.live.length !== capture.stock.length) {
    return 'The live and STOCK VF curves have different point counts.';
  }
  if (!matchesVfCurveReference(capture.stock, capture.live)) {
    return 'The live VF curve does not match the STOCK reference (only a common voltage origin may differ).';
  }
  const freqOffset = capture.baseline?.gpuFreqOffsetMhz;
  const voltOffset = capture.baseline?.gpuVoltOffsetV;
  if ((freqOffset !== null && freqOffset !== undefined && Math.abs(freqOffset) > 1e-9)
    || (voltOffset !== null && voltOffset !== undefined && Math.abs(voltOffset) > 1e-9)) {
    return 'Both core offsets must be zero before the VF scan.';
  }
  if (capture.fanControl && capture.fanMode !== 'auto') {
    return 'The fan must be in Auto mode before the VF scan.';
  }
  return null;
}

function createStatus(startedAt: number): VfScanStatus {
  return {
    phase: 'running',
    targetMode: 'overclock',
    rows: [],
    activeRow: -1,
    profile: null,
    profileSaved: false,
    validated: false,
    applied: false,
    keptMessage: null,
    ocMode: null,
    profileActivated: false,
    activationStatus: null,
    activationMessage: null,
    restored: false,
    journalCleared: false,
    modeRestored: false,
    voltageRequestedMv: null,
    voltageEffectiveMv: null,
    vramEffectiveMhz: null,
    vramStockMhz: null,
    vramValidated: false,
    restoreError: null,
    abortReason: null,
    failure: null,
    powerLimitW: null,
    baselineClockMhz: null,
    baselineTempC: null,
    finalCurve: null,
    message: 'Reading the VF curve…',
    startedAt,
    endedAt: null,
  };
}

interface VfWindowResult {
  aborted: boolean;
  abortReason: string | null;
  /** Soft VRAM window: hardware/temperature/no-proof is a stage-local fail. */
  failed: boolean;
  samples: number;
  /** Artifact-check delta observed inside this window. */
  artifactChecks: number;
  maxClock: number | null;
  maxMemClock: number | null;
  maxTemp: number | null;
  health: VfScanHealth;
  detail: string;
  /** The host ended the continuous session while this soft window ran. */
  sessionEnded?: boolean;
}

interface VfStepBackResult {
  ok: boolean;
  curve: VfCurvePoint[] | null;
  ended: boolean;
  detail: string;
}

interface VfAttemptResult {
  passed: boolean;
  held: boolean;
  curve: VfCurvePoint[] | null;
  samples: number;
  artifactChecks: number;
  health: VfScanHealth;
  tempC: number | null;
  observedMhz: number | null;
  deltaMhz: number | null;
  requestedMhz?: number | null;
  effectiveMhz?: number | null;
  topMhz?: number | null;
  previousTopMhz?: number | null;
  originMovedMv?: number | null;
  detail: string;
  aborted: boolean;
}

export async function runVfScan(
  api: VfScanRunApi,
  options: VfScanRunOptions,
): Promise<VfScanStatus> {
  const status = createStatus(api.now());
  const pollMs = Number.isFinite(options.pollMs) && (options.pollMs as number) > 0
    ? options.pollMs as number
    : 1000;
  const emit = (): void => options.onStatus(snapshot(status));
  const cancelled = (): boolean => options.isCancelled();
  let capture: VfScanCapture | null = null;
  let points: ReturnType<typeof selectVfScanPoints> = [];
  let liftCurve: VfCurvePoint[] | null = null;
  let lastVerified: VfCurvePoint[] = [];
  let scanRunId: string | null = null;
  let plRunId: string | null = null;
  let writes = 0;
  let steps = 0;
  let stepCounter = 0;
  let cancelledByUser = false;
  let aborted = false;
  let fatal = false;
  let endedHonestly = false;
  let unprovenWindow = false;
  let validated = false;
  let noPoints = false;
  let improved = false;
  let verifiedTopMhz = 0;
  let topToleranceMhz = 50;
  let plValue: number | null = null;
  let plSupported = false;
  let plRowIndex = -1;
  let baselineRowIndex = -1;
  let validateRowIndex = -1;

  let pointRowStart = -1;
  let vramPlan: ReturnType<typeof planVramStage> | null = null;
  let validationRowBudget = 4;
  // The Sysman device-health lane is ADVISORY: on cards whose Level Zero
  // `stype` constants are unverified it is permanently unreadable, and
  // gating a window on it made every VF run unrunnable. The lane is recorded
  // on the report (and named on passing rows) but never verifies a window;
  // an AVAILABLE lane that reports reset/repaired still aborts natively.
  const SYS_LANE_ADVISORY = 'Device-health lane unavailable (advisory); WHEA/TDR/artifact checks still gate this window.';
  let laneAdvisory: string | null = null;
  const noteLane = (sample: VfSessionSample | null | undefined): void => {
    if (!sample?.sysman) return;
    if (sample.sysman.available === false
      || (typeof sample.sysman.error === 'string' && sample.sysman.error.length > 0)) {
      laneAdvisory = SYS_LANE_ADVISORY;
    }
  };

  const budgetReason = (): string | null => {
    const budget = vfScanBudget({
      steps,
      writes,
      elapsedSec: Math.max(0, (api.now() - status.startedAt) / 1000),
    }, options.budget);
    return budget.allowed ? null : budget.reason;
  };

  const abort = (reason: string, detail: string, kind = 'abort'): void => {
    aborted = true;
    status.abortReason = reason + (detail ? ': ' + detail : '');
    status.failure = { kind, outcome: reason, detail };
    status.message = 'Stopped (' + status.abortReason + ').';
    emit();
  };

  const row = (index: number): VfScanRow | undefined => status.rows[index];

  const addHealth = (index: number, health: VfScanHealth, tempC: number | null): void => {
    const current = row(index);
    if (!current) return;
    current.health = maxHealth(current.health, health);
    if (typeof tempC === 'number' && Number.isFinite(tempC)) {
      current.tempC = current.tempC === null ? tempC : Math.max(current.tempC, tempC);
    }
  };

  const setRow = (index: number, patch: Partial<VfScanRow>): void => {
    const current = row(index);
    if (!current) return;
    const next: VfScanRow = { ...current, ...patch };
    if (patch.health) next.health = cloneHealth(patch.health);
    // Advisory lane: a passing row names the unavailable lane instead of the
    // window failing on it.
    if (laneAdvisory && next.state === 'passed' && typeof next.detail === 'string'
      && !next.detail.includes(SYS_LANE_ADVISORY)) {
      next.detail = (next.detail.length > 0 ? next.detail + ' ' : '') + SYS_LANE_ADVISORY;
    }
    status.rows[index] = next;
    emit();
  };

  const vfBlock = (pointIndex: number, curve: VfCurvePoint[], trialMv: number): VfScanJournalVf => {
    const point = curve[Math.max(0, pointIndex)] ?? curve[0];
    return {
      pointIndex,
      pointVoltageV: point?.voltageV ?? 0,
      targetFreqMhz: point?.freqMhz ?? 0,
      voltageTrialMv: trialMv,
      step: Math.min(64, stepCounter),
      stockCurve: cloneCurve(capture?.stock ?? []),
      restoreCurve: cloneCurve(capture?.stock ?? []),
      verifiedCurve: cloneCurve(lastVerified),
    };
  };

  const restoreBlock = (): VfScanJournalVf => ({
    pointIndex: -1,
    pointVoltageV: capture?.stock[0]?.voltageV ?? 0,
    targetFreqMhz: 0,
    voltageTrialMv: 0,
    step: Math.min(64, stepCounter),
    stockCurve: cloneCurve(capture?.stock ?? []),
    restoreCurve: cloneCurve(capture?.stock ?? []),
    verifiedCurve: cloneCurve(capture?.stock ?? []),
  });

  const pollOnce = async (runId: string): Promise<VfSessionSample | null> => {
    try {
      const sample = await api.pollStability(runId);
      noteLane(sample);
      return sample;
    } catch { return null; }
  };

  const terminal = (sample: VfSessionSample | null | undefined): boolean =>
    sample?.state === 'completed' || sample?.state === 'aborted';

  const waitForRunning = async (runId: string, timeoutMs: number, label: string): Promise<VfSessionSample | null> => {
    const deadline = api.now() + timeoutMs;
    while (api.now() < deadline) {
      if (cancelled()) { cancelledByUser = true; return null; }
      const sample = await pollOnce(runId);
      if (sample?.state === 'running') return sample;
      if (terminal(sample)) {
        abort('session-terminal', label + ' session ended before the scan.', 'session');
        return null;
      }
      await options.sleep(pollMs);
    }
    abort('session-timeout', label + ' session did not report a running state.', 'session');
    return null;
  };

  const pollToTerminal = async (
    runId: string,
    timeoutMs: number,
    base: VfSessionSample,
  ): Promise<{ latest: VfSessionSample; timedOut: boolean }> => {
    const deadline = api.now() + timeoutMs;
    let latest: VfSessionSample = base;
    while (api.now() < deadline) {
      if (cancelled()) { cancelledByUser = true; return { latest, timedOut: false }; }
      await options.sleep(pollMs);
      const sample = await pollOnce(runId);
      if (sample) latest = sample;
      if (latest.state !== 'running') return { latest, timedOut: false };
    }
    return { latest, timedOut: true };
  };

  const pollWindow = async (
    runId: string,
    durationMs: number,
    base: VfSessionSample | null,
    label: string,
    soft = false,
    softHealth = false,
  ): Promise<VfWindowResult> => {
    const start = api.now();
    const deadline = start + durationMs;
    let samples = 0;
    let artifactChecks = 0;
    let maxClock: number | null = null;
    let maxMemClock: number | null = null;
    let maxTemp: number | null = null;
    let health = cloneHealth(ZERO_HEALTH);
    let terminalSample: VfSessionSample | null = null;
    let lastFreshAt = start;
    let lastFreshCount = Number(base?.sampleCount ?? 0);
    const artifactBaseNumber = Number(base?.artifactChecks ?? 0);
    const artifactBase = Number.isFinite(artifactBaseNumber) ? artifactBaseNumber : 0;
    while (api.now() < deadline) {
      if (cancelled()) { cancelledByUser = true; break; }
      await options.sleep(pollMs);
      const sample = await pollOnce(runId);
      if (!sample) continue;
      if (!terminal(sample)) {
        const now = api.now();
        const count = Number(sample.sampleCount ?? 0);
        if (count > lastFreshCount) {
          // A recovered feed is not a hang: keep the window running. Only a
          // feed that never produces another fresh sample is workload-hung.
          lastFreshAt = now;
          lastFreshCount = count;
        } else if (lastFreshCount > 0 && now - lastFreshAt > 5000) {
          return {
            // A stale feed is a soft, step-local failure; a real TDR/driver
            // fault is classified separately and remains fatal.
            aborted: false, abortReason: 'workload-hung', samples, artifactChecks,
            maxClock, maxMemClock, maxTemp, health, failed: true, sessionEnded: true,
            detail: 'No fresh sample for ' + Math.max(0, now - lastFreshAt) + ' ms; the device stopped reporting.',
          };
        }
      }
      if (terminal(sample)) {
        terminalSample = sample;
        health = maxHealth(health, healthDelta(sample, base));
        break;
      }
      const sampleCount = Number(sample.sampleCount ?? 0);
      if (Number.isFinite(sampleCount) && sampleCount > 0) samples += 1;
      const checks = Number(sample.artifactChecks ?? 0);
      if (Number.isFinite(checks)) artifactChecks = Math.max(artifactChecks, Math.max(0, checks - artifactBase));
      const clock = Number(sample.gpuClockMhz);
      if (Number.isFinite(clock)) maxClock = maxClock === null ? clock : Math.max(maxClock, clock);
      const memory = Number(sample.vramClockMhz);
      if (Number.isFinite(memory)) maxMemClock = maxMemClock === null ? memory : Math.max(maxMemClock, memory);
      const temperature = Number(sample.tempC);
      if (Number.isFinite(temperature)) {
        maxTemp = maxTemp === null ? temperature : Math.max(maxTemp, temperature);
        if (temperature > VF_SCAN_ABORT_TEMP_C) {
          health = maxHealth(health, healthDelta(sample, base));
          return {
            aborted: !soft,
            abortReason: soft ? null : 'thermal-abort',
            samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: soft,
            detail: 'GPU reached ' + temperature + ' °C (limit ' + VF_SCAN_ABORT_TEMP_C + ' °C).',
          };
        }
      }
      health = maxHealth(health, healthDelta(sample, base));
      // An unreadable Sysman lane is advisory only (see laneAdvisory above);
      // it must not end the window.
      noteLane(sample);
      if (Number(sample.driverFaultCount ?? 0) > 0) {
        return {
          aborted: !soft, abortReason: soft ? null : 'driver-fault',
          samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: soft,
          sessionEnded: false,
          detail: 'A Display driver fault occurred in the ' + label + ' window.',
        };
      }
      const verdict = vfHealthVerdict(health, softHealth);
      if (verdict === 'soft') {
        return {
          aborted: false, abortReason: null,
          samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: true,
          sessionEnded: false,
          detail: 'Artifact/WHEA event during the ' + label + ' window.',
        };
      }
      if (verdict === 'hard') {
        return {
          aborted: !soft,
          abortReason: soft ? null : (health.tdrCount > 0 ? 'tdr' : 'health'),
          samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: soft,
          detail: health.tdrCount > 0
            ? 'TDR/device-removed during the ' + label + ' window.'
            : 'New hardware event during the ' + label + ' window.',
        };
      }
    }
    const staleMsAtEnd = Math.max(0, api.now() - lastFreshAt);
    if (!terminalSample && lastFreshCount > 0 && staleMsAtEnd > 5000) {
      return {
        aborted: false, abortReason: 'workload-hung', samples, artifactChecks,
        maxClock, maxMemClock, maxTemp, health, failed: true, sessionEnded: true,
        detail: 'No fresh sample for ' + staleMsAtEnd + ' ms; the device stopped reporting.',
      };
    }
    if (terminalSample) {
      const endedOutcome = String(terminalSample.outcome ?? '');
      const elapsed = Math.max(0, api.now() - start);
      if (endedOutcome === 'failed' || endedOutcome === 'warning' || endedOutcome === 'cancelled') {
        const terminalSoft = soft || (softHealth && endedOutcome !== 'cancelled');
        return {
          aborted: !terminalSoft, abortReason: terminalSoft ? null : 'session-terminal',
          samples, artifactChecks, maxClock, maxMemClock, maxTemp, health,
          failed: terminalSoft, sessionEnded: true,
          detail: label + ' reported ' + endedOutcome + ' before the window completed'
            + (terminalSoft ? '' : ' (session ended after ' + elapsed + ' ms of ' + durationMs + ' ms).'),
        };
      }
      if (String(terminalSample.state) === 'aborted') {
        const reason = String(terminalSample.abortReason ?? '');
        const softReason = reason === 'artifact-error' || reason === 'whea'
          || reason === 'artifact-progress' || reason === 'workload-error';
        if (softHealth && softReason) {
          return {
            aborted: false, abortReason: null,
            samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: true,
            sessionEnded: true,
            detail: (reason === 'artifact-error' || reason === 'whea'
              ? 'Artifact/WHEA ended the ' + label + ' window.'
              : 'The stability session ended on ' + reason + ' during the ' + label + ' window.'),
          };
        }
        if (!soft) {
          return {
            aborted: true, abortReason: reason || 'session-terminal',
            samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: false,
            sessionEnded: true,
            detail: label + ' session aborted after ' + elapsed + ' ms of ' + durationMs + ' ms'
              + (terminalSample.outcome ? ' (' + terminalSample.outcome + ').' : '.'),
          };
        }
      }
      if (elapsed < durationMs - Math.max(pollMs, 50)) {
        const terminalSoft = soft || softHealth;
        return {
          aborted: !terminalSoft, abortReason: terminalSoft ? null : 'session-terminal',
          samples, artifactChecks, maxClock, maxMemClock, maxTemp, health,
          failed: terminalSoft, sessionEnded: true,
          detail: label + ' session ended early after ' + elapsed + ' ms of ' + durationMs + ' ms.',
        };
      }
    }
    const proven = samples > 0 && artifactChecks > 0;
    return {
      aborted: false,
      abortReason: null,
      samples, artifactChecks, maxClock, maxMemClock, maxTemp, health, failed: !proven,
      sessionEnded: terminalSample !== null,
      detail: proven
        ? ''
        : 'No usable sample/artifact-check proof during the ' + label + ' window.',
    };
  };

  const journalVf = async (
    phase: VfScanJournalEntry['phase'],
    pointIndex: number,
    curve: VfCurvePoint[],
    trialMv: number,
    stepBack = false,
  ): Promise<boolean> => {
    stepCounter += 1;
    try {
      await api.journal({
        phase,
        stage: 'vf',
        target: pointIndex >= 0 ? curve[pointIndex]?.freqMhz ?? null : null,
        lastVerifiedMhz: 0,
        vf: vfBlock(pointIndex, curve, trialMv),
      });
      return true;
    } catch (error) {
      abort('journal', 'The VF journal could not be written before a ' + (stepBack ? 'step-back' : 'setter')
        + ': ' + (error instanceof Error ? error.message : String(error)), 'journal');
      return false;
    }
  };

  const applyCurveWithOffset = async (
    curve: VfCurvePoint[],
    baseline: VfCurvePoint[],
  ): Promise<VfApplyResponse | null> => api.applyCurve(curve, baseline);

  const stepBack = async (
    pointIndex: number,
    trialMv: number,
  ): Promise<VfStepBackResult> => {
    if (!capture) return { ok: false, curve: null, ended: false, detail: 'No VF capture.' };
    writes += 1;
    if (!await journalVf('step-back', pointIndex, lastVerified, trialMv, true)) {
      return { ok: false, curve: null, ended: false, detail: status.failure?.detail ?? 'Journal failure.' };
    }
    const failedLive = await api.readCurve().catch(() => null);
    const verifiedTop = verifiedTopMhz > 0 ? verifiedTopMhz : curveTopMhz(lastVerified);
    let response: VfApplyResponse | null = null;
    let reapplyFailed = false;
    try {
      response = await applyCurveWithOffset(lastVerified, failedLive ?? lastVerified);
    } catch {
      reapplyFailed = true;
    }
    const readback = response?.readBackCurve ?? await api.readCurve().catch(() => null);
    const invalid = adoptionError(readback, pointIndex);
    const readbackTop = readback ? curveTopMhz(readback) : null;
    if (!reapplyFailed && response && readback && !invalid
      && readbackTop !== null && verifiedTop !== null
      && readbackTop >= verifiedTop - topToleranceMhz - 1e-9) {
      const originMovedMv = Math.round((readback[0].voltageV - lastVerified[0].voltageV) * 1000);
      const keptTop = Math.max(verifiedTop, readbackTop);
      const within = readbackTop < verifiedTop - 1e-9;
      lastVerified = cloneCurve(readback);
      verifiedTopMhz = keptTop;
      return {
        ok: true, curve: lastVerified, ended: false,
        detail: 'Reverted to verified top ' + keptTop + ' MHz'
          + (within
            ? ' (read back ' + readbackTop + ' MHz, within the ' + topToleranceMhz
              + ' MHz normalization allowance' + (originMovedMv !== 0
                ? ', origin ' + (originMovedMv > 0 ? '+' : '') + originMovedMv + ' mV' : '') + ')'
            : (originMovedMv !== 0 ? ' (origin ' + (originMovedMv > 0 ? '+' : '') + originMovedMv + ' mV)' : ''))
          + '.',
      };
    }
    const reason = invalid
      ?? (reapplyFailed || !response ? 'the step-back re-apply did not return a verified curve'
        : readbackTop !== null && verifiedTop !== null && readbackTop < verifiedTop
          ? 'top dropped from ' + verifiedTop + ' to ' + readbackTop + ' MHz (over the '
            + topToleranceMhz + ' MHz allowance)'
          : 'the step-back read-back did not preserve the verified top');

    // Last resort: reset to the driver's fresh STOCK. This ends the scan
    // honestly (no profile when gains are lost), not as a restore-fatal abort.
    // The native VF writer requires zero offsets, so clear and verify the
    // scalar offset before the reset. A failed zero stays fail-closed.
    try {
      await api.restoreCurve(capture.stock);
      const restored = await api.readCurve().catch(() => null);
      if (restored && vfRestoreMatches(restored, capture.stock)) {
        lastVerified = cloneCurve(capture.stock);
        improved = false;
        fatal = true;
        endedHonestly = true;
        status.failure = {
          kind: 'curve',
          outcome: 'reset-fallback',
          detail: 'The step-back could not preserve the verified top (' + reason + '); reset to STOCK.',
        };
        status.message = 'Step-back reset to STOCK: ' + reason + '. The scan ended honestly.';
        return { ok: true, curve: lastVerified, ended: true, detail: status.message };
      }
    } catch { /* fall through to the hard failure */ }
    abort('step-back', 'The step-back write and reset-to-default could not be verified'
      + ' (' + reason + ').', 'step-back');
    return { ok: false, curve: null, ended: false, detail: 'Step-back unverified.' };
  };

  const classifyPl = (
    base: VfSessionSample,
    latest: VfSessionSample,
    timedOut: boolean,
  ): 'passed' | 'warning' | 'failed' | 'aborted' | 'timeout' => {
    if (timedOut || latest.state === 'running') return 'timeout';
    const health = healthDelta(latest, base);
    const temperature = Number(latest.tempC);
    if (health.tdrCount > 0 || health.artifactErrorCount > 0 || health.wheaCount > 0) return 'aborted';
    if (Number.isFinite(temperature) && temperature > VF_SCAN_ABORT_TEMP_C) return 'aborted';
    if (latest.state === 'aborted') return 'aborted';
    if (latest.outcome === 'warning' || latest.outcome === 'failed') return 'warning';
    if (latest.outcome === 'aborted' || latest.outcome === 'cancelled'
      || latest.outcome === 'unavailable' || latest.outcome === 'no-workload') return 'aborted';
    if (latest.state !== 'completed') return 'timeout';
    if (health.thresholdBreaches > 0) return 'warning';
    const samples = Number(latest.sampleCount ?? 0);
    const checks = Number(latest.artifactChecks ?? 0);
    if (!Number.isFinite(samples) || samples <= 0 || !Number.isFinite(checks) || checks <= 0) return 'failed';
    return 'passed';
  };

  const restoreScalars = async (stage: 'pl', label: string): Promise<boolean> => {
    if (!capture) return false;
    writes += 1;
    try {
      await api.journal({ phase: 'step-back', stage, target: capture.powerLimitW, lastVerifiedMhz: 0 });
    } catch { /* the scalar restore below is safety-critical */ }
    try {
      await api.restoreBaseline(capture.baseline);
      return await api.verifyBaseline(capture.baseline);
    } catch (error) {
      status.restoreError = 'The ' + label + ' restore failed: '
        + (error instanceof Error ? error.message : String(error));
      return false;
    }
  };

  const curveTopMhz = (curve: VfCurvePoint[]): number | null => {
    const values = curve.map((point) => point.freqMhz).filter((value) => Number.isFinite(value));
    return values.length > 0 ? Math.max(...values) : null;
  };

  /** Validate a whole-curve read-back without demanding the requested frequencies. */
  const adoptionError = (
    curve: VfCurvePoint[] | null | undefined,
    editedPointIndex: number,
  ): string | null => {
    if (!capture || !curve) return 'the setter returned no read-back curve';
    if (!isValidNativeVfCurve(curve, capture.range)) return 'the read-back is not a valid native VF curve';
    if (curve.length !== lastVerified.length) return 'the read-back point count changed';
    // The cap is the edited point's cap against the CURRENT adopted curve.
    // Other points are trusted to the top-frequency/shape adoption rule; a
    // stale stock-index cap produced phantom point labels here.
    if (editedPointIndex >= 0 && editedPointIndex < curve.length) {
      const cap = vfScanPointCapMhz(lastVerified, capture.range, editedPointIndex);
      if (!Number.isFinite(curve[editedPointIndex].freqMhz)
        || curve[editedPointIndex].freqMhz > cap + 1e-9) {
        return 'point #' + (editedPointIndex + 1) + ' read back '
          + curve[editedPointIndex].freqMhz + ' MHz, above its device cap ' + cap + ' MHz';
      }
    }
    return null;
  };

  const attemptCurve = async (
    scanPoint: ReturnType<typeof selectVfScanPoints>[number],
    targetCurve: VfCurvePoint[],
    trialMv: number,
    base: VfSessionSample | null,
    baselineClock: number | null,
  ): Promise<VfAttemptResult> => {
    const info = (observedMhz: number | null): { observedMhz: number | null; deltaMhz: number | null } => ({
      observedMhz,
      deltaMhz: observedMhz !== null && baselineClock !== null ? observedMhz - baselineClock : null,
    });
    const stopped = (detail: string, aborted: boolean, held = false, observedMhz: number | null = null): VfAttemptResult => ({
      passed: false, held, curve: null, samples: 0, artifactChecks: 0,
      health: cloneHealth(ZERO_HEALTH), tempC: null,
      requestedMhz: null, effectiveMhz: null, topMhz: null, previousTopMhz: null, originMovedMv: null,
      ...info(observedMhz), detail, aborted,
    });
    const retestPoint = async (): Promise<boolean> => {
      for (let attempt = 0; attempt < 3; attempt += 1) {
        if (await runValidation(vfPointRetestLabel(scanPoint.pointIndex, attempt))) return true;
        if (attempt >= 2) break;
        const down = stepCurveDown(lastVerified);
        if (!down) break;
        const applied = await applyCurveWithOffset(down, lastVerified);
        if (!applied || applied.ok === false) break;
        const live = applied.readBackCurve ?? await api.readCurve().catch(() => null);
        if (!live || !isValidNativeVfCurve(live, capture!.range)) break;
        lastVerified = cloneCurve(live);
      }
      return false;
    };
    if (!capture || !scanRunId) return stopped('No active VF session.', true);
    if (cancelled()) {
      cancelledByUser = true;
      return stopped('Cancelled.', false);
    }
    const budget = budgetReason();
    if (budget) {
      abort('budget', budget);
      return stopped('The scan budget is exhausted.', true);
    }
    writes += 1;
    if (!await journalVf('applying', scanPoint.pointIndex, targetCurve, trialMv)) {
      return stopped(status.failure?.detail ?? 'Journal failure.', true);
    }

    let response: VfApplyResponse | null = null;
    try {
      response = await applyCurveWithOffset(targetCurve, lastVerified);
    } catch (error) {
      const detail = 'The VF apply did not return a verified response: '
        + (error instanceof Error ? error.message : String(error));
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) return stopped(step.detail, false, false);
      if (!step.ok) return stopped(detail, true);
      return stopped(detail, false, true);
    }

    const readback = response?.readBackCurve ?? await api.readCurve().catch(() => null);
    const invalid = adoptionError(readback, scanPoint.pointIndex);
    const previousTop = verifiedTopMhz > 0 ? verifiedTopMhz : curveTopMhz(lastVerified);
    const effectiveTop = readback ? curveTopMhz(readback) : null;
    if (invalid || !readback || effectiveTop === null || previousTop === null) {
      const detail = invalid ?? 'the read-back top frequency is unavailable';
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) return stopped(step.detail, false, false);
      if (!step.ok) return stopped(detail, true);
      return stopped(detail, false, true);
    }
    if (effectiveTop < previousTop - topToleranceMhz - 1e-9) {
      const detail = 'The adopted curve top dropped from ' + previousTop + ' to ' + effectiveTop
        + ' MHz (over the ' + topToleranceMhz + ' MHz allowance).';
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) return stopped(step.detail, false, false);
      if (!step.ok) return stopped(detail, true);
      return stopped(detail, false, true);
    }
    const topWithinTolerance = effectiveTop < previousTop - 1e-9;
    const requestedMhz = targetCurve[scanPoint.pointIndex]?.freqMhz ?? null;
    const previousEdited = lastVerified[scanPoint.pointIndex]?.freqMhz ?? null;
    const effectiveMhz = readback[scanPoint.pointIndex]?.freqMhz ?? null;
    const originMovedMv = Math.round((readback[0].voltageV - lastVerified[0].voltageV) * 1000);
    const noGain = effectiveMhz !== null && previousEdited !== null && effectiveMhz <= previousEdited + 1e-9;
    const beforeLift = cloneCurve(lastVerified);
    const liftCopy = vfCurveLiftCopy(beforeLift, readback);
    lastVerified = cloneCurve(readback);
    verifiedTopMhz = Math.max(previousTop, effectiveTop);

    await options.sleep(VF_SCAN_SETTLE_SEC * 1000);
    let window = await pollWindow(scanRunId, VF_SCAN_STEP_SOAK_SEC * 1000, base, 'point', false, true);
    if (window.aborted) {
      abort(window.abortReason ?? 'session-terminal', window.detail, 'session');
      return {
        passed: false, held: false, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
        ...info(window.maxClock), detail: window.detail, aborted: true,
      };
    }
    if (window.sessionEnded && window.abortReason === 'workload-hung') {
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) {
        return {
          passed: false, held: false, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: step.detail, aborted: false,
        };
      }
      if (!step.ok || !await retestPoint()) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: 'Workload-hung at ' + Math.round(scanPoint.voltageV * 1000)
            + ' mV; the reverted point did not hold the 60 s retest.', aborted: true,
        };
      }
      return {
        passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
        ...info(window.maxClock), detail: 'Workload-hung at ' + Math.round(scanPoint.voltageV * 1000)
          + ' mV; reverted one step and passed the 60 s retest.', aborted: false,
      };
    }
    if (healthHasErrors(window.health)) {
      const cause = window.health.artifactErrorCount > 0 ? 'artifact'
        : window.health.wheaCount > 0 ? 'whea'
          : window.health.thresholdBreaches > 0 ? 'threshold' : 'health';
      const headline = vfPointHealthHeadline(cause, scanPoint.voltageV * 1000);
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) {
        return {
          passed: false, held: false, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: step.detail, aborted: false,
        };
      }
      if (!step.ok) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: headline, aborted: true,
        };
      }
      if (window.sessionEnded) {
        try {
          scanRunId = await startSessionWithRetry(Math.min(900, VF_SCAN_SESSION_SEC + 180), 'The stability session');
          const running = await waitForRunning(scanRunId, 30_000, 'VF');
          if (!running) {
            return {
              passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
              ...info(window.maxClock), detail: status.abortReason ?? 'The next point session did not start.', aborted: true,
            };
          }
        } catch (error) {
          abort('session-start', error instanceof Error ? error.message : String(error), 'session');
          return {
            passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
            ...info(window.maxClock), detail: status.abortReason ?? 'The next point session did not start.', aborted: true,
          };
        }
      }
      // The reverted point gets a 60 s retest. A failed retest steps the
      // curve down once more, bounded to two reverts; if nothing holds, the
      // scan stops honestly and restores.
      if (!await retestPoint()) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: status.abortReason ?? 'the reverted point did not hold 60 s.', aborted: true,
        };
      }
      return {
        passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
        ...info(window.maxClock), detail: headline, aborted: false,
      };
    }
    if (window.samples <= 0 || window.artifactChecks <= 0) {
      unprovenWindow = true;
      const detail = window.detail || 'No usable sample/artifact-check proof in the point window.';
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) {
        return {
          passed: false, held: false, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: step.detail, aborted: false,
        };
      }
      if (!step.ok) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail, aborted: true,
        };
      }
      if (!await retestPoint()) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: status.abortReason ?? 'the reverted point did not hold 60 s.', aborted: true,
        };
      }
      return {
        passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
        ...info(window.maxClock), detail: step.detail, aborted: false,
      };
    }
    if (window.health.thresholdBreaches > 0) {
      const detail = 'A threshold breach occurred in the point window.';
      const step = await stepBack(scanPoint.pointIndex, trialMv);
      if (step.ended) {
        return {
          passed: false, held: false, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: step.detail, aborted: false,
        };
      }
      if (!step.ok) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail, aborted: true,
        };
      }
      if (!await retestPoint()) {
        return {
          passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
          ...info(window.maxClock), detail: status.abortReason ?? 'the reverted point did not hold 60 s.', aborted: true,
        };
      }
      return {
        passed: false, held: true, curve: null, health: window.health, samples: window.samples, artifactChecks: window.artifactChecks, tempC: window.maxTemp,
        ...info(window.maxClock), detail: step.detail, aborted: false,
      };
    }
    // Safety-clean adopted read-back. The observed clock is informational
    // only; there is no target-clock or baseline gate here.
    const observation = info(window.maxClock);
    const originNote = originMovedMv !== 0 ? ', origin ' + (originMovedMv > 0 ? '+' : '') + originMovedMv + ' mV' : '';
    return {
      passed: !noGain,
      held: noGain,
      curve: lastVerified,
      samples: window.samples,
      artifactChecks: window.artifactChecks,
      health: window.health,
      tempC: window.maxTemp,
      requestedMhz,
      effectiveMhz,
      topMhz: effectiveTop,
      previousTopMhz: previousTop,
      originMovedMv,
      ...observation,
      detail: (liftCopy ? liftCopy + '. ' : '')
        + 'Adopted read-back: requested ' + (requestedMhz ?? '—') + ' MHz → effective '
        + (effectiveMhz ?? '—') + ' MHz; top ' + previousTop + ' → ' + effectiveTop + ' MHz'
        + (topWithinTolerance ? ' (within the ' + topToleranceMhz + ' MHz normalization allowance)' : '')
        + (noGain ? ' (no point gain)' : '') + originNote
        + (observation.observedMhz !== null
          ? '; observed ' + observation.observedMhz + ' MHz'
            + (observation.deltaMhz !== null ? ' (' + (observation.deltaMhz >= 0 ? '+' : '') + observation.deltaMhz + ' vs baseline)' : '')
          : '; observed clock unavailable')
        + '.',
      aborted: false,
    };
  };

  const runPowerLimit = async (): Promise<boolean> => {
    if (!capture) return false;
    const plRow = row(plRowIndex);
    if (!plRow) return false;
    const requested = capture.powerLimitMaxW;
    const fallback = capture.powerLimitFallbackW;
    const current = capture.powerLimitW;
    plSupported = requested !== null && Number.isFinite(requested)
      && current !== null && Number.isFinite(current);
    if (!plSupported) {
      setRow(plRowIndex, { state: 'skipped', target: requested, detail: 'Power limit is not exposed.' });
      return true;
    }
    plValue = current;
    if ((requested as number) <= (current as number) + 1e-9) {
      setRow(plRowIndex, {
        state: 'skipped', target: current,
        detail: 'Already at the maximum power limit.',
      });
      return true;
    }

    const setPlMessage = (text: string): void => {
      status.message = text;
      emit();
    };
    const attemptPl = async (target: number): Promise<number | null> => {
      writes += 1;
      await api.journal({ phase: 'applying', stage: 'pl', target, lastVerifiedMhz: 0 });
      await api.applyPowerLimit(target);
      const actual = await api.readPowerLimit().catch(() => null);
      return actual !== null && Number.isFinite(actual) ? actual : target;
    };
    const restoreAndHold = async (detail: string): Promise<boolean> => {
      if (!await restoreScalars('pl', 'power limit')) {
        abort('pl-restore', detail + ' The pre-sweep power limit could not be restored.', 'pl');
        setRow(plRowIndex, { state: 'failed', detail });
        return false;
      }
      plValue = capture?.powerLimitW ?? null;
      setRow(plRowIndex, { state: 'held', target: requested, detail });
      setPlMessage('Power limit held at the pre-sweep value.');
      return true;
    };

    setRow(plRowIndex, { state: 'running', target: requested, detail: null });
    setPlMessage('Applying the power-limit ceiling…');
    const budget = budgetReason();
    if (budget) {
      abort('budget', budget);
      setRow(plRowIndex, { state: 'failed', detail: 'The scan budget is exhausted.' });
      return false;
    }

    // Try the app's PL ceiling first; on refusal, try the driver-reported
    // caps ceiling once. The read-back is the actual maximum: a lower value
    // is reported as the driver clamp, not as a generic refusal.
    let applied: number = current as number;
    let clamped = false;
    let plDetail: string | null = null;
    let requestedError: string | null = null;
    try {
      applied = (await attemptPl(requested as number)) as number;
      clamped = applied < (requested as number) - 0.1;
      plDetail = clamped
        ? 'PL max ' + applied + ' W (driver clamp; requested ' + requested + ' W).'
        : 'Maximum power limit verified (' + applied + ' W).';
    } catch (error) {
      requestedError = error instanceof Error ? error.message : String(error);
    }

    if (requestedError) {
      const canFallback = fallback !== null && Number.isFinite(fallback)
        && fallback > applied + 1e-9 && fallback < (requested as number) - 1e-9;
      if (canFallback) {
        setPlMessage('Requested ' + requested + ' W was refused; trying the driver ceiling ' + fallback + ' W…');
        try {
          applied = (await attemptPl(fallback as number)) as number;
          clamped = true;
          plDetail = 'PL max ' + applied + ' W (driver clamp; requested ' + requested + ' W).';
        } catch (fallbackError) {
          const detail = 'The power limit did not verify: requested ' + requested
            + ' W (' + requestedError + '); driver ceiling ' + fallback + ' W ('
            + (fallbackError instanceof Error ? fallbackError.message : String(fallbackError)) + ').';
          return restoreAndHold(detail);
        }
      } else {
        return restoreAndHold('The power limit did not verify: requested ' + requested
          + ' W (' + requestedError + ').');
      }
    }

    plValue = applied;
    setRow(plRowIndex, {
      state: 'running',
      target: requested,
      detail: plDetail,
    });
    setPlMessage('Checking the power limit (' + applied + ' W) for ' + VF_SCAN_PL_SOAK_SEC + ' s…');

    try {
      plRunId = await api.startStability(VF_SCAN_PL_SOAK_SEC);
      const base = await waitForRunning(plRunId, 30_000, 'PL');
      if (!base) {
        if (cancelledByUser || aborted) return false;
        return restoreAndHold('The power-limit soak did not start.');
      }
      const result = await pollToTerminal(plRunId, (VF_SCAN_PL_SOAK_SEC + 120) * 1000, base);
      if (cancelledByUser) {
        try { await api.cancelStability(plRunId); } catch { /* already final */ }
        plRunId = null;
        return false;
      }
      const health = healthDelta(result.latest, base);
      const temp = Number(result.latest.tempC);
      setRow(plRowIndex, {
        health,
        tempC: Number.isFinite(temp) ? temp : null,
      });
      const verdict = classifyPl(base, result.latest, result.timedOut);
      if (verdict === 'passed') {
        plValue = applied;
        const raised = applied > (current as number) + 0.1;
        setRow(plRowIndex, {
          state: raised ? 'passed' : 'held',
          target: applied,
          detail: plDetail,
        });
        setPlMessage(clamped
          ? (raised
            ? 'PL max ' + applied + ' W (driver clamp; requested ' + requested + ' W).'
            : 'Power limit held at the pre-sweep driver ceiling ' + applied + ' W.')
          : 'Power limit verified at ' + applied + ' W.');
        // A terminal PL status can be observed before the native run clears
        // its active slot while it persists the report. Join that finish
        // before starting the continuous session, or the start is refused.
        if (plRunId) {
          try { await api.cancelStability(plRunId); } catch { /* already final */ }
          plRunId = null;
        }
        return true;
      }
      if (verdict === 'warning' || verdict === 'failed' || verdict === 'timeout') {
        if (verdict === 'timeout') {
          try { await api.cancelStability(plRunId); } catch { /* already final */ }
        }
        plRunId = null;
        return restoreAndHold('Power-limit soak: '
          + (verdict === 'timeout' ? 'no terminal result; ' : verdict + '; ')
          + 'held at the pre-sweep value.');
      }
      abort('pl-' + verdict, 'The power limit did not pass its 15 s window.', 'pl');
      setRow(plRowIndex, { state: 'failed', detail: 'Power-limit safety abort.' });
      return false;
    } catch (error) {
      const detail = 'The power-limit soak failed to run: '
        + (error instanceof Error ? error.message : String(error));
      return restoreAndHold(detail);
    }
  };

  const runStockBaseline = async (): Promise<boolean> => {
    if (!capture || !scanRunId) return false;
    setRow(baselineRowIndex, { state: 'running', detail: null });
    status.message = 'Capturing the 8 s STOCK clock baseline…';
    emit();
    const base = await waitForRunning(scanRunId, 30_000, 'baseline');
    if (!base) {
      setRow(baselineRowIndex, { state: 'failed', detail: status.abortReason ?? 'No baseline session.' });
      return false;
    }
    let window = await pollWindow(scanRunId, VF_SCAN_STEP_SOAK_SEC * 1000, base, 'baseline', false, true);
    if (window.aborted) {
      addHealth(baselineRowIndex, window.health, window.maxTemp);
      abort(window.abortReason ?? 'session-terminal', window.detail, 'session');
      setRow(baselineRowIndex, {
        state: 'failed', observedMhz: window.maxClock, deltaMhz: 0,
        samples: window.samples, artifactChecks: window.artifactChecks, detail: window.detail,
      });
      return false;
    }
    // A soft health event in the stock baseline gets one retry. A second one
    // stops the scan honestly; only TDR/device-removed is an immediate abort.
    if (healthHasErrors(window.health) || (window.sessionEnded && window.failed)) {
      let retryBase = base;
      if (window.sessionEnded) {
        try {
          scanRunId = await startSessionWithRetry(Math.min(900, VF_SCAN_SESSION_SEC + 180), 'The stability session');
          retryBase = await waitForRunning(scanRunId, 30_000, 'baseline retry') ?? base;
        } catch (error) {
          abort('session-start', error instanceof Error ? error.message : String(error), 'session');
          setRow(baselineRowIndex, {
            state: 'failed', observedMhz: window.maxClock, deltaMhz: 0,
            samples: window.samples, artifactChecks: window.artifactChecks, detail: status.abortReason ?? 'The baseline retry session did not start.',
          });
          return false;
        }
      }
      await options.sleep(pollMs);
      window = await pollWindow(scanRunId, VF_SCAN_STEP_SOAK_SEC * 1000, retryBase, 'baseline retry', false, true);
      if (window.aborted || healthHasErrors(window.health)) {
        addHealth(baselineRowIndex, window.health, window.maxTemp);
        abort('health', window.detail || 'New hardware error in the stock baseline retry window.', 'health');
        setRow(baselineRowIndex, {
          state: 'failed', observedMhz: window.maxClock, deltaMhz: 0,
          samples: window.samples, artifactChecks: window.artifactChecks, detail: window.detail,
        });
        return false;
      }
    }
    addHealth(baselineRowIndex, window.health, window.maxTemp);
    status.baselineClockMhz = window.maxClock;
    status.baselineTempC = window.maxTemp;
    if (window.samples <= 0 || window.artifactChecks <= 0) {
      abort('unproven', window.detail || 'The stock baseline produced no sample/artifact proof.', 'baseline');
      setRow(baselineRowIndex, {
        state: 'failed', observedMhz: window.maxClock, deltaMhz: window.maxClock !== null ? 0 : null,
        samples: window.samples, artifactChecks: window.artifactChecks,
        detail: window.detail || 'No sample/artifact proof.',
      });
      return false;
    }
    const detail = window.health.thresholdBreaches > 0
      ? 'Stock baseline observed with ' + window.health.thresholdBreaches + ' threshold breach(es).'
      : 'Stock baseline captured' + (window.maxClock !== null ? ' (' + window.maxClock + ' MHz).' : '.');
    setRow(baselineRowIndex, {
      state: 'passed',
      observedMhz: window.maxClock,
      deltaMhz: window.maxClock !== null ? 0 : null,
      samples: window.samples,
      artifactChecks: window.artifactChecks,
      detail,
    });
    return true;
  };

  /** Apply the +30 mV intent as a whole-curve frequency lift. */
  const applyLift = async (): Promise<boolean> => {
    if (!capture || !scanRunId || !liftCurve) return false;
    setRow(2, { state: 'running', detail: 'Applying the curve-only +30 mV lift…' });
    const live = await api.readCurve().catch(() => null);
    try {
      await api.journal({ phase: 'applying', stage: 'vf', target: null, lastVerifiedMhz: 0 });
    } catch { /* best effort */ }
    const result = await api.applyCurve(liftCurve, live ?? capture.live);
    if (!result.ok) {
      const detail = [result.code ?? 'no code', result.message ?? null]
        .filter((part): part is string => !!part).join(': ');
      abort('curve-lift', 'The curve-only +30 mV lift was refused (' + detail + ').', 'vf');
      setRow(2, { state: 'failed', detail: 'The curve-only +30 mV lift was refused.' });
      return false;
    }
    const readBack = result.readBackCurve ?? await api.readCurve().catch(() => null);
    if (!readBack || !isValidNativeVfCurve(readBack, capture.range)) {
      abort('curve-lift', 'The curve-only +30 mV lift did not read back as a valid native curve.', 'vf');
      setRow(2, { state: 'failed', detail: 'The curve-only +30 mV lift did not read back as a valid native curve.' });
      return false;
    }
    lastVerified = readBack;
    verifiedTopMhz = curveTopMhz(lastVerified) ?? verifiedTopMhz;
    try {
      await api.journal({ phase: 'soaking', stage: 'vf', target: null, lastVerifiedMhz: verifiedTopMhz });
    } catch { /* best effort */ }
    setRow(2, { state: 'passed', effectiveShiftMv: 30, detail: 'Curve-only +30 mV lift applied.' });
    return true;
  };

  const runPoint = async (
    scanPoint: ReturnType<typeof selectVfScanPoints>[number],
    pointRowIndex: number,
  ): Promise<void> => {
    if (!capture || !scanRunId) return;
    const pointRow = row(pointRowIndex);
    if (!pointRow) return;
    // If the adopted origin moved, the originally selected voltage may no
    // longer exist in the live curve. Re-select the same array index from the
    // current origin instead of writing an off-origin point.
    let activePoint = scanPoint;
    const currentPoint = lastVerified[scanPoint.pointIndex];
    if (!currentPoint || Math.abs(currentPoint.voltageV - scanPoint.voltageV) > 0.0005) {
      const reselected = selectVfScanPoints(lastVerified, capture.range)
        .find((point) => point.pointIndex === scanPoint.pointIndex);
      if (!reselected) {
        setRow(pointRowIndex, {
          state: 'skipped',
          detail: 'The selected point voltage is no longer present in the adopted origin.',
        });
        return;
      }
      activePoint = reselected;
    }
    const pointIndex = activePoint.pointIndex;
    const startMhz = lastVerified[pointIndex]?.freqMhz ?? activePoint.startFreqMhz;
    const deviceStep = Math.max(
      10,
      Number.isFinite(capture.range.frequencyStepMhz) && (capture.range.frequencyStepMhz as number) > 0
        ? capture.range.frequencyStepMhz as number
        : 10,
    );
    // Cover the point's available headroom in at most four bounded steps;
    // never go below the device's frequency increment.
    const stepMhz = Math.max(
      deviceStep,
      Math.ceil(Math.max(0, activePoint.capFreqMhz - startMhz) / VF_SCAN_MAX_STEPS_PER_POINT),
    );
    const targets: number[] = [];
    for (let step = 1; step <= VF_SCAN_MAX_STEPS_PER_POINT; step += 1) {
      const target = Math.min(startMhz + step * stepMhz, activePoint.capFreqMhz);
      if (target > startMhz && target <= activePoint.capFreqMhz && !targets.includes(target)) targets.push(target);
      if (target >= activePoint.capFreqMhz) break;
    }
    let clampedPoint = false;
    if (targets.length === 0) {
      // Never skip a point: run its window on the current rung and label the
      // lift as clamped rather than dropping the row.
      targets.push(startMhz);
      clampedPoint = true;
    }

    const base = await waitForRunning(scanRunId, 30_000, 'point');
    if (!base) {
      if (cancelledByUser || aborted) setRow(pointRowIndex, { state: 'failed', detail: status.abortReason ?? 'Cancelled.' });
      return;
    }
    setRow(pointRowIndex, { state: 'running', detail: null });
    status.message = 'Testing point #' + (pointIndex + 1) + ' (' + Math.round(activePoint.voltageV * 1000) + ' mV)…';
    emit();

    let pointPassed = false;
    let lastAttempted = startMhz;
    let lastEffective: number | null = null;
    let lastDetail: string | null = null;
    let lastObserved: number | null = null;
    let pointObservedMax: number | null = null;
    let lastSamples = 0;
    let lastArtifactChecks = 0;
    let passedSamples = 0;
    let passedArtifactChecks = 0;
    let passedDetail: string | null = null;

    for (const target of targets) {
      if (cancelled()) { cancelledByUser = true; break; }
      const budget = budgetReason();
      if (budget) {
        abort('budget', budget);
        lastDetail = 'The scan budget is exhausted.';
        break;
      }
      steps += 1;
      lastAttempted = target;
      setRow(pointRowIndex, { target, detail: null });
      const built = buildVfTarget(lastVerified, pointIndex, target, capture.range);
      if ('refusal' in built) {
        lastDetail = 'The target was refused: ' + built.refusal + '.';
        break;
      }
      const attempt = await attemptCurve(activePoint, built.curve, 0, base, status.baselineClockMhz);
      lastSamples = attempt.samples;
      lastArtifactChecks = attempt.artifactChecks;
      if (typeof attempt.effectiveMhz === 'number') lastEffective = attempt.effectiveMhz;
      addHealth(pointRowIndex, attempt.health, attempt.tempC);
      if (attempt.observedMhz !== null) {
        lastObserved = attempt.observedMhz;
        pointObservedMax = pointObservedMax === null
          ? attempt.observedMhz
          : Math.max(pointObservedMax, attempt.observedMhz);
      }
      if (attempt.aborted || cancelledByUser || endedHonestly) { lastDetail = attempt.detail; break; }
      if (attempt.passed) {
        lastVerified = attempt.curve as VfCurvePoint[];
        pointPassed = true;
        improved = true;
        passedSamples = attempt.samples;
        passedArtifactChecks = attempt.artifactChecks;
        passedDetail = attempt.detail;
        setRow(pointRowIndex, {
          target: lastAttempted,
          effectiveMhz: attempt.effectiveMhz ?? lastVerified[pointIndex].freqMhz,
          voltageV: lastVerified[pointIndex].voltageV,
          observedMhz: attempt.observedMhz,
          deltaMhz: attempt.deltaMhz,
          samples: attempt.samples,
          artifactChecks: attempt.artifactChecks,
          detail: attempt.detail,
        });
        continue;
      }
      // A no-gain adoption keeps the returned curve and ends this point; a
      // real failed/no-op apply or threshold breach ends it too. The sweep
      // continues to the next point.
      if (attempt.held && attempt.curve) lastVerified = attempt.curve;
      lastDetail = attempt.detail;
      break;
    }

    const observed = pointObservedMax ?? lastObserved;
    const baseDetail = pointPassed
      ? (passedDetail ?? 'Accepted read-back.')
        + (lastDetail && lastDetail !== passedDetail ? ' Later step ended: ' + lastDetail : '')
      : lastDetail;
    const rowDetail = clampedPoint
      ? 'clamped: no representable lift above ' + startMhz + ' MHz; ' + (baseDetail ?? 'tested the current rung.')
      : baseDetail;
    setRow(pointRowIndex, {
      state: aborted || endedHonestly ? 'failed' : pointPassed ? 'passed' : 'held',
      target: lastAttempted,
      effectiveMhz: pointPassed
        ? lastVerified[pointIndex].freqMhz
        : lastEffective,
      voltageV: pointPassed ? lastVerified[pointIndex].voltageV : activePoint.voltageV,
      observedMhz: observed,
      deltaMhz: observed !== null && status.baselineClockMhz !== null
        ? observed - status.baselineClockMhz
        : null,
      // A passed point keeps the evidence from the window that passed; a
      // later refused/over-cap step must not blank it to 0/0.
      samples: pointPassed ? passedSamples : lastSamples,
      artifactChecks: pointPassed ? passedArtifactChecks : lastArtifactChecks,
      detail: rowDetail,
    });
  };

  const runValidation = async (label = 'Validation 60 s'): Promise<boolean> => {
    if (!capture || !scanRunId) return false;
    const validateRow = row(validateRowIndex);
    if (!validateRow) return false;
    const base = await waitForRunning(scanRunId, 30_000, 'validation');
    if (!base) {
      setRow(validateRowIndex, { state: 'failed', detail: status.abortReason ?? 'No validation session.' });
      return false;
    }
    const targetPoint = lastVerified[lastVerified.length - 1];
    setRow(validateRowIndex, {
      state: 'running',
      label,
      target: targetPoint?.freqMhz ?? null,
      voltageV: targetPoint?.voltageV ?? null,
      observedMhz: null,
      deltaMhz: null,
      detail: null,
    });
    status.message = 'Running the 60 s final VF validation…';
    emit();
    const window = await pollWindow(scanRunId, VF_SCAN_FINAL_SOAK_SEC * 1000, base, 'validation', false, true);
    addHealth(validateRowIndex, window.health, window.maxTemp);
    if (window.aborted) {
      abort(window.abortReason ?? 'session-terminal', window.detail, 'session');
      setRow(validateRowIndex, {
        state: 'failed', samples: window.samples, artifactChecks: window.artifactChecks, detail: window.detail,
      });
      return false;
    }
    if (window.sessionEnded && window.abortReason === 'workload-hung') {
      setRow(validateRowIndex, {
        state: 'failed', samples: window.samples, artifactChecks: window.artifactChecks,
        detail: 'Workload-hung during the validation window.',
      });
      return false;
    }
    if (healthHasErrors(window.health)) {
      // Artifact/WHEA is a failed validation tuple, not a fatal scan.
      setRow(validateRowIndex, {
        state: 'failed', samples: window.samples, artifactChecks: window.artifactChecks,
        detail: window.detail || 'Artifact/WHEA event in the validation window.',
      });
      return false;
    }
    const observed = window.maxClock;
    const delta = observed !== null && status.baselineClockMhz !== null
      ? observed - status.baselineClockMhz
      : null;
    if (window.samples <= 0 || window.artifactChecks <= 0) {
      setRow(validateRowIndex, {
        state: 'failed',
        observedMhz: observed,
        deltaMhz: delta,
        samples: window.samples,
        artifactChecks: window.artifactChecks,
        detail: window.detail || 'No usable sample/artifact-check proof in the 60 s validation.',
      });
      return false;
    }
    if (window.health.thresholdBreaches > 0) {
      setRow(validateRowIndex, {
        state: 'failed',
        observedMhz: observed,
        deltaMhz: delta,
        samples: window.samples,
        artifactChecks: window.artifactChecks,
        detail: 'A threshold breach occurred in the 60 s validation.',
      });
      return false;
    }
    let live: VfCurvePoint[] | null = null;
    try { live = await api.readCurve(); } catch { live = null; }
    if (!live || !vfRestoreMatches(live, lastVerified)) {
      setRow(validateRowIndex, {
        state: 'failed',
        observedMhz: observed,
        deltaMhz: delta,
        samples: window.samples,
        artifactChecks: window.artifactChecks,
        detail: 'The whole-curve read-back changed during validation.',
      });
      return false;
    }
    setRow(validateRowIndex, {
      state: 'passed',
      target: targetPoint?.freqMhz ?? null,
      voltageV: targetPoint?.voltageV ?? null,
      observedMhz: observed,
      deltaMhz: delta,
      samples: window.samples,
      artifactChecks: window.artifactChecks,
      detail: 'No new error/temperature event; read-back matches the validated curve'
        + (observed !== null ? ' (observed ' + observed + ' MHz).' : '.'),
    });
    return true;
  };

  const stepCurveDown = (curve: VfCurvePoint[]): VfCurvePoint[] | null => {
    if (!capture || curve.length === 0) return null;
    let topIndex = 0;
    for (let index = 1; index < curve.length; index += 1) {
      if (curve[index].freqMhz > curve[topIndex].freqMhz) topIndex = index;
    }
    const step = Number(capture.range.frequencyStepMhz);
    const amount = Number.isFinite(step) && step > 0 ? step : 10;
    const floor = Math.max(
      capture.stock[topIndex]?.freqMhz ?? 0,
      topIndex > 0 ? curve[topIndex - 1].freqMhz + amount : 0,
    );
    const next = cloneCurve(curve);
    const maxFreq = curve[topIndex].freqMhz;
    for (let index = 0; index < next.length; index += 1) {
      if (next[index].freqMhz === maxFreq) next[index] = { ...next[index], freqMhz: next[index].freqMhz - amount };
    }
    if (next[topIndex].freqMhz < floor || !isValidNativeVfCurve(next, capture.range)) return null;
    return next;
  };

  const appendValidationRow = (label: string): number => {
    status.rows.push({
      kind: 'validate', pointIndex: null, voltageV: null, target: null,
      state: 'pending', tempC: null, observedMhz: null, deltaMhz: null,
      samples: null, artifactChecks: null,
      health: cloneHealth(ZERO_HEALTH), detail: null, label,
    });
    validateRowIndex = status.rows.length - 1;
    return validateRowIndex;
  };

  const applyValidationCandidate = async (curve: VfCurvePoint[], vram: number): Promise<boolean> => {
    if (!capture) return false;
    const applyVram = api.applyVram;
    if (!applyVram) return false;
    if (status.vramEffectiveMhz !== vram) {
      try {
        await api.journal({ phase: 'step-back', stage: 'vram', target: vram, lastVerifiedMhz: 0 });
        const effective = await applyVram(vram);
        const live = api.readVram ? await api.readVram().catch(() => null) : null;
        if (typeof live === 'number' && Number.isFinite(live) && Math.abs(live - vram) > 0.5) {
          throw new Error('the VRAM read-back was ' + live + ' MHz, not ' + vram + ' MHz');
        }
        if (typeof effective === 'number' && Number.isFinite(effective) && Math.abs(effective - vram) > 0.5) {
          throw new Error('the VRAM setter returned ' + effective + ' MHz, not ' + vram + ' MHz');
        }
        status.vramEffectiveMhz = vram;
      } catch (error) {
        abort('vram-step-back', 'The VRAM step-back did not verify: '
          + (error instanceof Error ? error.message : String(error)), 'vram');
        return false;
      }
    }
    if (JSON.stringify(curve) !== JSON.stringify(lastVerified)) {
      const current = await api.readCurve().catch(() => null);
      if (current && vfRestoreMatches(current, curve)) {
        lastVerified = cloneCurve(current);
        return true;
      }
      try {
        const response = await applyCurveWithOffset(curve, lastVerified);
        if (response && response.ok === false) {
          throw new Error(response.message ?? response.code ?? 'the curve write was refused');
        }
        const live = response?.readBackCurve ?? await api.readCurve().catch(() => null);
        if (!live || !isValidNativeVfCurve(live, capture.range)) {
          throw new Error('the curve read-back is not a valid native curve');
        }
        lastVerified = cloneCurve(live);
      } catch (error) {
        abort('vf-step-back', 'The VF step-back did not verify: '
          + (error instanceof Error ? error.message : String(error)), 'vf');
        return false;
      }
    }
    return true;
  };

  const runValidationSearch = async (): Promise<boolean> => {
    if (!capture || !scanRunId || !vramPlan) return false;
    const stockVram = typeof vramPlan.current === 'number' ? vramPlan.current : 0;
    const baseVram = status.vramEffectiveMhz ?? stockVram;
    const baseCurve = cloneCurve(lastVerified);
    const vramStep = Math.max(1, Number(vramPlan.stepSize ?? 25) || 25);
    const downCurve = stepCurveDown(baseCurve);
    const candidates: Array<{ curve: VfCurvePoint[]; vram: number; cause: 'top' | 'vram' | 'core' | 'both' }> = [
      { curve: baseCurve, vram: baseVram, cause: 'top' },
    ];
    if (baseVram > stockVram + 0.5) candidates.push({ curve: baseCurve, vram: baseVram - vramStep, cause: 'vram' });
    if (downCurve && baseVram > stockVram + 0.5) {
      candidates.push({ curve: downCurve, vram: baseVram, cause: 'core' });
      candidates.push({ curve: downCurve, vram: baseVram - vramStep, cause: 'both' });
    } else if (downCurve) {
      candidates.push({ curve: downCurve, vram: baseVram, cause: 'core' });
    }
    const candidateLimit = Math.max(1, Math.min(4, validationRowBudget - 1));
    const list = candidates.slice(0, candidateLimit);
    let rowsLeft = validationRowBudget;
    let lastFailure = '';

    const ensure = async (): Promise<boolean> => {
      if (scanRunId) {
        try { await api.cancelStability(scanRunId); } catch { /* already final */ }
      }
      try {
        scanRunId = await startSessionWithRetry(vramValidationSessionSeconds(), 'The stability session');
        return true;
      } catch (error) {
        abort('session-start', error instanceof Error ? error.message : String(error), 'session');
        return false;
      }
    };
    const attempt = async (curve: VfCurvePoint[], vram: number, label: string): Promise<boolean> => {
      if (!await ensure()) return false;
      if (!await applyValidationCandidate(curve, vram)) return false;
      lastVerified = cloneCurve(curve);
      const rowIndex = status.rows[validateRowIndex]?.label === undefined
        ? validateRowIndex
        : appendValidationRow(label);
      status.rows[rowIndex] = {
        ...status.rows[rowIndex], kind: 'validate', label, state: 'running',
        target: curve[curve.length - 1]?.freqMhz ?? null,
        voltageV: curve[curve.length - 1]?.voltageV ?? null,
        observedMhz: null, deltaMhz: null, samples: null, artifactChecks: null, detail: null,
        health: cloneHealth(ZERO_HEALTH),
      };
      validateRowIndex = rowIndex;
      status.activeRow = rowIndex;
      status.message = 'Retesting ' + vram + ' MHz with the full tuning for 60 s.';
      emit();
      const ok = await runValidation();
      return ok;
    };
    try {
      for (let index = 0; index < list.length; index += 1) {
        if (rowsLeft <= 0) break;
        const candidate = list[index];
        const topMhz = Math.max(...candidate.curve.map((point) => point.freqMhz));
        const label = 'Validation 60 s · (curve ' + Math.round(topMhz)
          + ' MHz / VRAM ' + candidate.vram + ' MHz)';
        const ok = await attempt(candidate.curve, candidate.vram, label);
        if (aborted) return false;
        rowsLeft -= 1;
        if (!ok) {
          const row = status.rows[validateRowIndex];
          lastFailure = row?.detail ?? status.abortReason ?? 'validation failed';
          const infrastructure = (row?.samples ?? 0) <= 0
            || /No usable|session|could not start/i.test(lastFailure);
          if (infrastructure) {
            status.keptMessage = 'The 60 s validation could not run — ' + lastFailure
              + ' Restoring the pre-sweep settings; no profile saved.';
            status.message = status.keptMessage;
            return false;
          }
          status.message = 'Validation failed — retesting the next safe tuple for 60 s.';
          continue;
        }
        if (index === 0) {
          status.vramEffectiveMhz = candidate.vram;
          status.vramValidated = candidate.vram > stockVram;
          status.keptMessage = 'Kept: curve ' + Math.round(Math.max(...candidate.curve.map((point) => point.freqMhz)))
            + ' MHz, VRAM ' + candidate.vram + ' MHz — validated 60 s.';
          status.message = status.keptMessage;
          return true;
        }
        // The step-down tuple passed its own single 60 s validation. No
        // second window runs on the same tuple.
        status.vramEffectiveMhz = candidate.vram;
        status.vramValidated = candidate.vram > stockVram;
        status.keptMessage = 'Kept: curve ' + Math.round(Math.max(...candidate.curve.map((point) => point.freqMhz)))
          + ' MHz, VRAM ' + candidate.vram + ' MHz — validated 60 s.';
        status.message = status.keptMessage;
        return true;
      }
      status.keptMessage = 'No tuning tuple held for 60 s — restoring the pre-sweep settings; no profile saved.';
      status.message = status.keptMessage;
      status.failure = { kind: 'validation', outcome: 'validation-failed', detail: lastFailure };
      return false;
    } finally {
      /* scanRunId is cancelled by the caller's finally. */
    }
  };

  const startSessionWithRetry = async (seconds: number, label: string): Promise<string> => {
    let lastDetail = '';
    for (let attempt = 0; attempt < 4; attempt += 1) {
      try {
        return await api.startStability(seconds);
      } catch (error) {
        lastDetail = error instanceof Error ? error.message : String(error);
        if (!/already active|already running|already started/i.test(lastDetail)) {
          throw new Error(label + ' could not start: ' + lastDetail);
        }
        if (attempt === 3) break;
        await options.sleep(pollMs);
      }
    }
    throw new Error(label + ' could not start: the previous Stability Lab session is still active ('
      + lastDetail + ').');
  };

  const runVramStage = async (): Promise<boolean> => {
    if (!capture || !scanRunId || !vramPlan) return true;
    status.vramStockMhz = vramPlan.current;
    status.vramEffectiveMhz = vramPlan.current;
    if (vramPlan.skipReason !== null || vramPlan.steps.length === 0) return true;
    const stock = vramPlan.current;
    if (typeof stock !== 'number' || !Number.isFinite(stock)) return true;
    if (!api.applyVram) {
      abort('vram-unsupported', 'The VRAM setter is unavailable in this build.', 'vram');
      return false;
    }
    const firstRow = status.rows.findIndex((row) => row.kind === 'vram');
    const passing: number[] = [];
    let sessionEnded = false;
    const vramCause = (window: VfWindowResult): VramStepBackCause => {
      if (window.abortReason === 'workload-hung') return 'workload-hung';
      if (typeof window.maxTemp === 'number' && window.maxTemp > VF_SCAN_ABORT_TEMP_C) return 'thermal';
      if (window.health.artifactErrorCount > 0) return 'artifact';
      if (window.health.tdrCount > 0) return 'tdr';
      if (window.health.wheaCount > 0) return 'whea';
      if (window.samples <= 0) return 'no-samples';
      if (window.health.thresholdBreaches > 0 || window.artifactChecks <= 0) return 'health';
      return 'failed';
    };

    const applyVramValue = async (value: number): Promise<boolean> => {
      try {
        await api.journal({ phase: 'step-back', stage: 'vram', target: value, lastVerifiedMhz: 0 });
        const effective = await api.applyVram?.(value);
        const live = api.readVram ? await api.readVram().catch(() => null) : null;
        if (typeof live === 'number' && Number.isFinite(live) && Math.abs(live - value) > 0.5) {
          throw new Error('the VRAM read-back was ' + live + ' MHz, not ' + value + ' MHz');
        }
        if (typeof effective === 'number' && Number.isFinite(effective) && Math.abs(effective - value) > 0.5) {
          throw new Error('the VRAM setter returned ' + effective + ' MHz, not ' + value + ' MHz');
        }
        return true;
      } catch (error) {
        abort('vram-step-back', 'The VRAM step-back did not verify: '
          + (error instanceof Error ? error.message : String(error)), 'vram');
        return false;
      }
    };

    for (let index = 0; index < vramPlan.steps.length; index += 1) {
      if (cancelled()) {
        cancelledByUser = true;
        await applyVramValue(stock);
        return false;
      }
      const requested = vramPlan.steps[index];
      const rowIndex = firstRow + index;
      status.activeRow = rowIndex;
      setRow(rowIndex, { state: 'running', target: requested, detail: null });
      status.message = 'Applying VRAM ' + requested + ' MHz…';
      emit();
      let effective = requested;
      try {
        await api.journal({ phase: 'applying', stage: 'vram', target: requested, lastVerifiedMhz: 0 });
        effective = (await api.applyVram(requested)) ?? requested;
      } catch (error) {
        abort('vram-apply', 'The VRAM setter did not verify: '
          + (error instanceof Error ? error.message : String(error)), 'vram');
        setRow(rowIndex, { state: 'failed', detail: status.failure?.detail ?? 'VRAM apply failed.' });
        await applyVramValue(stock);
        return false;
      }
      await options.sleep(AUTO_OC_VRAM_SETTLE_SEC * 1000);
      const base = await pollOnce(scanRunId);
      setRow(rowIndex, { state: 'running', target: effective });
      status.message = 'Testing VRAM ' + effective + ' MHz for ' + AUTO_OC_VRAM_SOAK_SEC + ' s…';
      emit();
      const window = await pollWindow(scanRunId, AUTO_OC_VRAM_SOAK_SEC * 1000, base, 'VRAM', true);
      addHealth(rowIndex, window.health, window.maxTemp);
      setRow(rowIndex, {
        observedMemMhz: window.maxMemClock,
        deltaMemMhz: window.maxMemClock !== null ? Math.round(window.maxMemClock - stock) : null,
        samples: window.samples,
        artifactChecks: window.artifactChecks,
        tempC: window.maxTemp,
        detail: window.detail,
      });
      if (cancelledByUser) {
        await applyVramValue(stock);
        return false;
      }
      if (window.sessionEnded === true) sessionEnded = true;
      if (window.aborted) {
        abort(window.abortReason ?? 'session-terminal', window.detail, 'session');
        setRow(rowIndex, { state: 'failed', detail: window.detail });
        await applyVramValue(stock);
        return false;
      }
      if (!window.failed) {
        passing.push(effective);
        setRow(rowIndex, { state: 'passed', detail: 'VRAM ' + effective + ' MHz passed the 8 s window.' });
        status.message = 'VRAM ' + effective + ' MHz passed.';
        emit();
        continue;
      }
      const lastGood = passing.length > 0 ? passing[passing.length - 1] : stock;
      const cause = vramCause(window);
      const headline = vramStepBackHeadline(cause, effective, lastGood, window.samples, window.artifactChecks);
      setRow(rowIndex, {
        state: 'failed',
        detail: vramRowDetail(headline, {
          samples: window.samples, checks: window.artifactChecks,
          tempC: window.maxTemp, observedMhz: window.maxMemClock,
        }),
      });
      status.message = headline;
      emit();
      break;
    }

    const lastGood = passing.length > 0 ? passing[passing.length - 1] : stock;
    if (!await applyVramValue(lastGood)) return false;
    status.vramEffectiveMhz = lastGood;
    status.vramValidated = passing.length > 0 && lastGood > stock;
    status.message = passing.length > 0
      ? 'Retesting the full tuning at ' + lastGood + ' MHz for 60 s…'
      : vramNoStepHeadline(stock);
    emit();

    // The step window may have ended the continuous session. Start a fresh
    // session with its own 60 s + margin budget before the combined validation.
    let live: VfSessionSample | null = null;
    try { live = await pollOnce(scanRunId); } catch { live = null; }
    if (sessionEnded || !live || terminal(live)) {
      try {
        scanRunId = await startSessionWithRetry(vramValidationSessionSeconds(), 'The stability session');
      } catch (error) {
        abort('session-start', error instanceof Error ? error.message : String(error), 'session');
        return false;
      }
    }
    return true;
  };

  let captureValid = false;
  try {
    status.message = 'Capturing the VF curve…';
    emit();
    capture = await api.capture();
    const error = captureError(capture);
    if (error) {
      status.failure = { kind: 'capture', outcome: 'invalid-capture', detail: error };
      status.message = error;
      fatal = true;
    } else {
      captureValid = true;
    status.targetMode = capture.targetMode;
    lastVerified = cloneCurve(capture.live);
    verifiedTopMhz = curveTopMhz(lastVerified) ?? 0;
    const deviceFrequencyStep = Number(capture.range.frequencyStepMhz);
    topToleranceMhz = Math.max(50, Number.isFinite(deviceFrequencyStep) && deviceFrequencyStep > 0 ? deviceFrequencyStep : 10);
    liftCurve = vfVoltageLiftCurve(capture.stock, VF_SCAN_CURVE_LIFT_V, capture.range);
    points = selectVfScanPoints(liftCurve, capture.range);
    vramPlan = planVramStage(capture.vram ?? { supported: false, current: null, range: null });
    validationRowBudget = vramValidationAttempts(vramPlan.steps.length);
    status.vramStockMhz = vramPlan.current;
    status.vramEffectiveMhz = vramPlan.current;
    plRowIndex = 0;
    baselineRowIndex = 1;
    pointRowStart = 3;
    status.rows = [
      {
        kind: 'pl', pointIndex: null, voltageV: null,
        target: capture.powerLimitMaxW ?? capture.powerLimitW,
        state: 'pending', tempC: null, observedMhz: null, deltaMhz: null,
        samples: null, artifactChecks: null,
        health: cloneHealth(ZERO_HEALTH), detail: null,
      },
      {
        kind: 'baseline', pointIndex: null, voltageV: null, target: null,
        state: 'pending', tempC: null, observedMhz: null, deltaMhz: null,
        samples: null, artifactChecks: null,
        health: cloneHealth(ZERO_HEALTH), detail: null,
      },
      {
        kind: 'voltage', pointIndex: null, voltageV: null, target: 30,
        state: 'pending', tempC: null, observedMhz: null, deltaMhz: null,
        samples: null, artifactChecks: null, requestedShiftMv: 30, effectiveShiftMv: null,
        health: cloneHealth(ZERO_HEALTH), detail: null,
      },
      ...points.map((point): VfScanRow => ({
        kind: 'point',
        pointIndex: point.pointIndex,
        voltageV: point.voltageV,
        target: point.startFreqMhz,
        state: 'pending',
        tempC: null,
        observedMhz: null,
        deltaMhz: null,
        samples: null,
        artifactChecks: null,
        health: cloneHealth(ZERO_HEALTH),
        detail: null,
      })),
      ...(vramPlan.skipReason === null
        ? vramPlan.steps.map((value): VfScanRow => ({
          kind: 'vram',
          pointIndex: null,
          voltageV: null,
          target: value,
          state: 'pending',
          tempC: null,
          observedMhz: null,
          deltaMhz: null,
          samples: null,
          artifactChecks: null,
          observedMemMhz: null,
          deltaMemMhz: null,
          health: cloneHealth(ZERO_HEALTH),
          detail: null,
        }))
        : []),
      {
        kind: 'validate', pointIndex: null, voltageV: null, target: null,
        state: 'pending', tempC: null, observedMhz: null, deltaMhz: null,
        samples: null, artifactChecks: null,
        health: cloneHealth(ZERO_HEALTH), detail: null,
      },
    ];
    validateRowIndex = status.rows.findIndex((row) => row.kind === 'validate');
    status.activeRow = plRowIndex;
    emit();

    if (points.length === 0) {
      noPoints = true;
      status.message = 'No VF point has frequency headroom.';
      setRow(plRowIndex, { state: 'skipped', detail: 'No VF scan is needed.' });
      setRow(baselineRowIndex, { state: 'skipped', detail: 'No VF scan is needed.' });
      setRow(2, { state: 'skipped', detail: 'No VF scan is needed.' });
      setRow(validateRowIndex, { state: 'skipped', detail: 'No VF scan is needed.' });
    } else {
      const plContinue = await runPowerLimit();
      if (plContinue && !cancelledByUser && !aborted) {
        try {
          const vramBudget = vramPlan && vramPlan.skipReason === null
            ? vramSessionSeconds(vramPlan.steps.length, validationRowBudget)
            : 0;
          // The Stability contract clamps a run to 900 s. The scan's own
          // budget aborts a pathological scan long before that; reserving the
          // VRAM steps and the one combined validation here keep one session for
          // the normal envelope.
          scanRunId = await startSessionWithRetry(
            Math.min(900, VF_SCAN_SESSION_SEC + vramBudget),
            'The stability session',
          );
          const running = await waitForRunning(scanRunId, 30_000, 'VF');
          if (!running) {
            if (!cancelledByUser && !aborted) {
              abort('session-start', 'The stability session could not start: it did not report a running state.', 'session');
            }
          }
        } catch (error) {
          abort('session-start', error instanceof Error ? error.message : String(error), 'session');
        }
        if (scanRunId && !cancelledByUser && !aborted) {
          const baselineOk = await runStockBaseline();
          if (baselineOk) {
            const liftOk = await applyLift();
            if (liftOk) {
              for (let index = 0; index < points.length; index += 1) {
                status.activeRow = pointRowStart + index;
                emit();
                await runPoint(points[index], status.activeRow);
                if (cancelledByUser || aborted || endedHonestly) break;
              }
              // D: VRAM steps first (last-good revert on failure), then ONE
              // 60 s validation of the full tuple on the same session.
              if (!cancelledByUser && !aborted && !endedHonestly) {
                const vramOk = await runVramStage();
                if (vramOk && !cancelledByUser && !aborted && !endedHonestly) {
                  status.activeRow = validateRowIndex;
                  emit();
                  validated = await runValidationSearch();
                  if (!validated && !cancelledByUser && !aborted && !endedHonestly && !status.failure) {
                    const top = capture.stock.reduce((max, point) => Math.max(max, Number(point.freqMhz)), 0);
                    status.failure = {
                      kind: 'validation',
                      outcome: 'validation-failed',
                      detail: (status.rows.find((row) => row.kind === 'validate')?.detail
                        ?? 'The combined 60 s validation failed.')
                        + ' (curve top ' + top + ' MHz, VRAM '
                        + (status.vramEffectiveMhz ?? 'unknown') + ' MHz)',
                    };
                  }
                }
              }
            }
          }
        }
      }
    }
    }
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    status.failure = { kind: 'runner', outcome: 'error', detail };
    status.message = 'VF Auto Tuning stopped: ' + detail;
    fatal = true;
  } finally {
    if (scanRunId) {
      try { await api.cancelStability(scanRunId); } catch { /* already final */ }
    }
    if (plRunId) {
      try { await api.cancelStability(plRunId); } catch { /* already final */ }
    }

    const success = captureValid && !!capture && validated && !aborted && !cancelledByUser
      && !fatal && !endedHonestly && !unprovenWindow && improved
      && points.length > 0;

    const restorePreSweep = async (): Promise<void> => {
      let curveRestored = true;
      let scalarRestored = true;
      if (captureValid && capture) {
        try {
          try {
            await api.journal({
              phase: 'restoring', stage: 'vf', target: null, lastVerifiedMhz: 0, vf: restoreBlock(),
            });
          } catch { /* the absolute restore below is safety-critical */ }
          // The preflight guarantees eligible LIVE==STOCK, so the final
          // restore is an origin-independent reset-to-default of the captured
          // STOCK curve (the modal sends vfCurveResetToDefault).
          await api.restoreCurve(capture.stock);
          const live = await api.readCurve().catch(() => null);
          curveRestored = !!live && vfRestoreMatches(live, capture.stock);
          if (!curveRestored) status.restoreError = 'The absolute VF curve restore did not verify.';
        } catch (error) {
          curveRestored = false;
          status.restoreError = 'The absolute VF curve restore failed: '
            + (error instanceof Error ? error.message : String(error));
        }
        try {
          await api.restoreBaseline(capture.baseline);
          scalarRestored = await api.verifyBaseline(capture.baseline);
          if (!scalarRestored) {
            status.restoreError = (status.restoreError ? status.restoreError + ' ' : '')
              + 'The pre-sweep PL/scalars did not verify as restored.';
          }
        } catch (error) {
          scalarRestored = false;
          status.restoreError = (status.restoreError ? status.restoreError + ' ' : '')
            + 'The pre-sweep PL/scalar restore failed: '
            + (error instanceof Error ? error.message : String(error));
        }
      }
      const targetMode = capture?.mode ?? 'stock';
      try {
        const observed = await api.setMode(targetMode);
        const verdict = vfModeRestoreVerdict(observed, targetMode);
        status.modeRestored = verdict.restored;
        if (verdict.message) {
          status.restoreError = (status.restoreError ? status.restoreError + ' ' : '') + verdict.message;
        }
      } catch (error) {
        status.modeRestored = false;
        status.restoreError = (status.restoreError ? status.restoreError + ' ' : '')
          + 'OC mode restore failed: ' + (error instanceof Error ? error.message : String(error));
      }
      status.restored = curveRestored && scalarRestored && status.modeRestored;
      if (captureValid && status.restored) {
        try {
          await api.clearJournal();
          status.journalCleared = true;
        } catch {
          status.journalCleared = false;
        }
      }
      status.applied = false;
      status.ocMode = 'stock';
      if (capture) status.finalCurve = cloneCurve(capture.stock);
      status.powerLimitW = plSupported && capture ? capture.powerLimitW : null;
    };

    if (success && capture) {
      status.phase = 'completed';
      status.message = 'Verifying the applied VF profile…';
      emit();
      let mode: 'stock' | 'advanced' | null = null;
      try { mode = await api.setMode('advanced'); } catch { mode = null; }
      const live = await api.readCurve().catch(() => null);
      const curveHeld = !!live && vfRestoreMatches(live, lastVerified);
      let plHeld = true;
      if (plSupported && plValue !== null) {
        const livePl = await api.readPowerLimit().catch(() => null);
        plHeld = livePl !== null && Math.abs(livePl - plValue) <= 0.1;
      }
      let vramHeld = true;
      if (typeof status.vramEffectiveMhz === 'number' && api.readVram) {
        const liveVram = await api.readVram().catch(() => null);
        vramHeld = liveVram !== null && Math.abs(liveVram - status.vramEffectiveMhz) <= 0.5;
      }
      const profile = vfProfileSettings(
        lastVerified,
        capture.stock,
        plSupported ? (plValue ?? undefined) : undefined,
        'auto',
        status.vramEffectiveMhz,
      );
      status.profile = profile;
      let save: { saved: boolean; activated: boolean; status: string; message?: string } = {
        saved: false, activated: false, status: 'error',
      };
      try {
        save = await api.saveProfile(profile);
      } catch (error) {
        save = {
          saved: false, activated: false, status: 'error',
          message: error instanceof Error ? error.message : String(error),
        };
      }
      status.profileSaved = save.saved;
      status.profileActivated = save.activated;
      status.activationStatus = save.status;
      status.activationMessage = save.message ?? null;
      if (mode === 'advanced' && curveHeld && plHeld && vramHeld && save.saved && save.activated) {
        status.applied = true;
        status.ocMode = 'advanced';
        status.validated = true;
        status.restored = false;
        status.modeRestored = false;
        status.finalCurve = cloneCurve(lastVerified);
        status.powerLimitW = plSupported ? plValue : null;
        try {
          await api.clearJournal();
          status.journalCleared = true;
        } catch {
          status.journalCleared = false;
        }
        status.phase = 'completed';
        status.keptMessage = tuningFinishedCurve(curveTopMhz(lastVerified), status.vramEffectiveMhz, 30);
        status.message = status.keptMessage;
      } else {
        status.failure = {
          kind: 'apply',
          outcome: !curveHeld || !plHeld || !vramHeld || mode !== 'advanced' ? 'verify-failed' : 'activation-failed',
          detail: save.message ?? (!curveHeld
            ? 'The verified VF curve did not hold.'
            : !plHeld ? 'The power limit did not hold.'
              : !vramHeld ? 'The confirmed VRAM clock did not hold.'
                  : mode !== 'advanced' ? 'The OC mode did not advance.'
                    : 'The profile was not activated.'),
        };
        await restorePreSweep();
        status.phase = 'failed';
        status.message = 'The VF profile could not be kept active; the pre-sweep VF curve and settings were restored.'
          + (status.activationMessage ? ' (' + status.activationMessage + ')' : '');
      }
    } else {
      status.phase = 'restoring';
      status.message = 'Restoring the VF curve and pre-sweep settings…';
      emit();
      await restorePreSweep();
      status.phase = !status.restored
        ? 'failed'
        : cancelledByUser
          ? 'cancelled'
          : (aborted || fatal) ? 'failed'
            : ((validated && !unprovenWindow) || noPoints) ? 'completed' : 'failed';
      const restoreText = status.restored
        ? 'the pre-sweep VF curve and settings were restored.'
        : 'the restore could NOT be verified'
          + (status.restoreError ? ' (' + status.restoreError + ')' : '') + '.';
      status.message = !status.restored
        ? 'Restore failed: ' + (status.restoreError ?? 'the VF curve or scalars did not verify') + '.'
        : cancelledByUser
          ? 'VF Auto Tuning cancelled; ' + restoreText
          : aborted
            ? 'VF Auto Tuning stopped (' + (status.abortReason ?? 'safety event') + '); ' + restoreText
            : endedHonestly
              ? 'VF Auto Tuning stopped after a step-back reset to STOCK'
                + (status.failure?.detail ? ' (' + status.failure.detail + ')' : '')
                + '; ' + restoreText
              : noPoints
                ? 'No VF point had frequency headroom; ' + restoreText
                : unprovenWindow
                  ? 'The VF scan had an unproven point; no profile was saved. ' + restoreText
                  : !validated
                    ? 'The VF scan did not pass the final 60 s validation; ' + restoreText
                    : 'VF Auto Tuning complete; ' + restoreText;
    }

    status.validated = validated;
    status.activeRow = -1;
    status.endedAt = api.now();
    emit();
  }
  return snapshot(status);
}
