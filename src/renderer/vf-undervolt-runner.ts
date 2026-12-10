// Arc Power - curve-only VF Undervolt runner (DOM-free).
//
// Walks k*, k*−1, ... downward, applies each curve, settles 3 s, runs a 24 s
// evidence window, and keeps the lowest-voltage candidate that holds the stock
// clock inside the baseline noise band, reached the rung it lifted and loaded
// the GPU. Then one 60 s validation and a saved/activated curve-only profile.
// No scalar voltage offset exists in this flow; the voltage effect is measured
// (gpuVoltageV) or derived from the stock curve mapping.

import { isValidNativeVfCurve, type VfCurvePoint } from './pure/vf-curve.ts';
import type { VfCurveRange } from './types.ts';
import { vfCurveLiftCopy, vfIsVoltageOnlyWrite, vfRestoreMatches } from './pure/vf-scan.ts';
import {
  VF_UNDERVOLT_MAX_CANDIDATES, VF_UNDERVOLT_SETTLE_SEC, VF_UNDERVOLT_WINDOW_SEC,
  VF_UNDERVOLT_TERMINAL_GRACE_MS, VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_TARGET_MV,
  VF_UNDERVOLT_MAX_RETESTS, VF_UNDERVOLT_PROBE_INTERVAL, VF_UNDERVOLT_REACH_TOLERANCE_MHZ,
  buildVfUndervoltPlan, vfUndervoltCandidatesFor, vfUndervoltReachMhz, vfUndervoltReachTargetMhz,
  vfUndervoltSessionSeconds,
} from './pure/vf-undervolt.ts';
import {
  AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC, AUTO_OC_VRAM_STEP_MHZ, AUTO_OC_VRAM_TARGET_MHZ,
  autoOcStressEvidence, isAutoOcRetryableWindowAbortReason, planVramStage,
  type AutoOcStageInput, type AutoOcStressEvidence,
} from './pure/auto-oc.ts';
import {
  vfDerivedVoltageDeltaMv, vfStockVoltageAtMv, vfUndervoltAnchor,
} from './pure/vf-voltage.ts';
import { tuningFinishedUndervolt } from './pure/auto-tuning-copy.ts';
import type { AutoOcBaseline } from './auto-oc-runner.ts';

export interface VfUndervoltWindow {
  state?: 'running' | 'completed' | 'aborted' | string | null;
  outcome?: string | null;
  abortReason?: string | null;
  sampleCount?: number | null;
  artifactChecks?: number | null;
  tdrCount?: number | null;
  artifactErrorCount?: number | null;
  wheaErrorCount?: number | null;
  wheaAvailable?: boolean | null;
  sysmanAvailable?: boolean | null;
  sysmanError?: string | null;
  driverFaultCount?: number | null;
  thresholdBreaches?: number | null;
  tempC?: number | null;
  /** The host's own end timestamp (ISO). When present it is the authority on
   *  how long the session actually ran. */
  endedAt?: string | null;
  /** VRAM temperature the native status publishes (report only, never gated). */
  vramTempC?: number | null;
  gpuClockMhz?: number | null;
  vramClockMhz?: number | null;
  gpuVoltageV?: number | null;
  powerW?: number | null;
  /* The native workload's own accounting. Additive: a host that does not
   * publish them leaves them absent and the window is then "unverified", never
   * a silent pass. */
  workloadError?: string | null;
  workloadErrors?: number | null;
  workloadThreadFinished?: boolean | null;
  workloadSubmits?: number | null;
  /** Cumulative unique-DRAM bytes retired (the counter the rate is derived from). */
  workloadUniqueBytes?: number | null;
  /** The host's published since-start unique traffic rate. */
  workloadUniqueBytesPerSec?: number | null;
}

/**
 * The driver's native VF range as the runner sees it. The modal passes the
 * full `vfCurveRange`; a host that publishes only the frequency band is still
 * accepted, and the range-aware read-back check then falls back to the ordered
 * shape check.
 */
export type VfUndervoltRange = Pick<VfCurveRange, 'freqMinMhz' | 'freqMaxMhz'>
  & Partial<Omit<VfCurveRange, 'freqMinMhz' | 'freqMaxMhz'>>;

export interface VfUndervoltCapture {
  stock: VfCurvePoint[];
  live: VfCurvePoint[];
  range: VfUndervoltRange | null;
  baseline: AutoOcBaseline;
  deviceKey: string;
  mode: string;
  powerLimitW: number | null;
  vramMhz: number | null;
  /** Scalar VRAM stage input (same shape as Auto OC / VF Overclock). */
  vram?: AutoOcStageInput;
}

export interface VfUndervoltApplyResult {
  ok: boolean;
  readBackCurve?: VfCurvePoint[] | null;
  code?: string | null;
  message?: string | null;
  readBackEqual?: boolean | null;
  /** The native activation verdict for this write ('exact', 'normalized-small',
   *  'adopted-upward', 'normalized-divergent', 'refused-upward'). */
  activationVerdict?: string | null;
  /** The driver-resolved top minus the requested top (MHz). A downward
   *  re-solve is NEGATIVE and is adopted, not refused. */
  topDeltaMhz?: number | null;
  /** Largest absolute per-point frequency divergence (MHz). */
  maxFrequencyDeltaMhz?: number | null;
  /** The driver changed a valid curve and the read-back is its own solution. */
  driverAdjusted?: boolean | null;
  /** The driver reported success but the LIVE curve did not change. */
  silentNoop?: boolean | null;
}

/** One applied curve plus the native verdict that came with it. */
interface VfUndervoltAppliedCurve {
  /** The curve the driver reports as LIVE (the effective curve). */
  curve: VfCurvePoint[];
  activationVerdict: string | null;
  topDeltaMhz: number | null;
  maxFrequencyDeltaMhz: number | null;
  driverAdjusted: boolean;
  /** The driver reported a success/no-op without changing the LIVE curve: the
   *  edit was ignored. The requested draft stays as it is. */
  ignored: boolean;
  message: string | null;
}

export interface VfUndervoltJournalEntry {
  phase: 'applying' | 'soaking' | 'step-back' | 'restoring' | 'completed';
  stage: 'vf' | null;
  label: string;
  requested: VfCurvePoint[] | null;
  verified: VfCurvePoint[] | null;
}

export interface VfUndervoltApi {
  capture(): Promise<VfUndervoltCapture>;
  journal(entry: VfUndervoltJournalEntry): Promise<void>;
  clearJournal(): Promise<void>;
  /** `probeInterval` is the workload's per-run probe cadence (submissions
   *  between render-integrity checks); omitted = native default. */
  startSession(seconds: number, options?: { probeInterval?: number }): Promise<string>;
  pollSession(runId: string): Promise<VfUndervoltWindow | null>;
  cancelSession(runId: string): Promise<void>;
  applyCurve(curve: VfCurvePoint[], previous: VfCurvePoint[]): Promise<VfUndervoltApplyResult>;
  /** The LIVE curve, or null when the driver cannot be read. A null is never
   *  replaced by a synthetic STOCK table: an unreadable confirm is unverified,
   *  not a pass. */
  readCurve(): Promise<VfCurvePoint[] | null>;
  applyVram?(mhz: number): Promise<number>;
  readVram?(): Promise<number | null>;
  restoreCurve(stock: VfCurvePoint[]): Promise<void>;
  restoreBaseline(baseline: AutoOcBaseline): Promise<void>;
  verifyBaseline(baseline: AutoOcBaseline): Promise<boolean>;
  restoreMode(): Promise<void>;
  saveProfile(input: {
    curve: VfCurvePoint[];
    powerLimitW: number | null;
    vramMhz: number | null;
  }): Promise<{ saved: boolean; activated: boolean; status: string; message?: string }>;
  now(): number;
}

export interface VfUndervoltRowResult {
  id: string;
  kind: 'baseline' | 'candidate' | 'vram' | 'validation';
  offset: number | null;
  /** Display MHz for a VRAM step row; null otherwise. */
  vramMhz: number | null;
  label: string;
  /** `unverified` is a window that ran but whose probe/load/reach evidence is
   *  missing: it is never a pass and never a hardware failure. */
  state: 'pending' | 'running' | 'passed' | 'failed' | 'unverified' | 'skipped';
  detail: string;
  meanClockMhz: number | null;
  maxClockMhz: number | null;
  spreadMhz: number | null;
  measuredVoltageV: number | null;
  voltageDeltaMv: number | null;
  tempC: number | null;
  /** VRAM temperature reported on a VRAM row (report only; nothing gates on it). */
  vramTempC: number | null;
  samples: number;
  artifactChecks: number;
  /** True when the row is NOT proven: missing probe check, load or reach
   *  evidence. Reported honestly instead of a pass. */
  unverified: boolean;
  curve: VfCurvePoint[] | null;
}

export interface VfUndervoltStatus {
  phase: 'idle' | 'running' | 'restoring' | 'completed' | 'failed' | 'cancelled';
  rows: VfUndervoltRowResult[];
  activeIndex: number;
  baselineMeanMhz: number | null;
  noiseMhz: number | null;
  anchorIndex: number | null;
  winner: VfCurvePoint[] | null;
  winnerMeanMhz: number | null;
  voltageDeltaMv: number | null;
  voltageMeasured: boolean;
  /** True when the walk was stopped by the -100 mV target or the hard cap. */
  boundReached: boolean;
  /** True when a candidate failed and ended the walk before its bound. */
  limitFound: boolean;
  /** Human note when the walk bound, rather than a failed candidate, ended it. */
  winnerNote: string | null;
  profileSaved: boolean;
  profileActivated: boolean;
  activationStatus: string | null;
  activationMessage: string | null;
  journalCleared: boolean;
  restored: boolean;
  fatal: string | null;
  claim: string;
  message: string;
}

export interface VfUndervoltOptions {
  isCancelled(): boolean;
  onStatus(status: VfUndervoltStatus): void;
  sleep(ms: number): Promise<void>;
  pollMs?: number;
  abortTemperatureC?: number;
}

const SYS_LANE_ADVISORY = 'Device-health lane unavailable (advisory); WHEA/TDR/artifact checks still gate this window.';

function mean(values: number[]): number | null {
  const finite = values.filter((value) => Number.isFinite(value));
  if (finite.length === 0) return null;
  return finite.reduce((sum, value) => sum + value, 0) / finite.length;
}

function max(values: number[]): number | null {
  const finite = values.filter((value) => Number.isFinite(value));
  if (finite.length === 0) return null;
  return Math.max(...finite);
}

function cloneCurve(curve: readonly VfCurvePoint[]): VfCurvePoint[] {
  return curve.map((point) => ({ voltageV: Number(point.voltageV), freqMhz: Number(point.freqMhz) }));
}

function clampCurve(curve: VfCurvePoint[], range: VfUndervoltCapture['range']): VfCurvePoint[] {
  if (!range) return cloneCurve(curve);
  const min = Number(range.freqMinMhz);
  const max = Number(range.freqMaxMhz);
  const out: VfCurvePoint[] = [];
  for (const point of curve) {
    let freq = Math.round(Number(point.freqMhz));
    if (Number.isFinite(min) && freq < min) freq = Math.ceil(min);
    if (Number.isFinite(max) && freq > max) freq = Math.floor(max);
    if (out.length > 0 && freq < out[out.length - 1].freqMhz) freq = out[out.length - 1].freqMhz;
    out.push({ voltageV: Number(point.voltageV), freqMhz: freq });
  }
  return out;
}

function validCurve(curve: VfCurvePoint[] | null | undefined): curve is VfCurvePoint[] {
  return Array.isArray(curve) && curve.length >= 2
    && curve.every((point, index) => Number.isFinite(point.voltageV) && Number.isFinite(point.freqMhz)
      && (index === 0 || (point.voltageV > curve[index - 1].voltageV && point.freqMhz >= curve[index - 1].freqMhz)));
}

/** True when the capture published a COMPLETE native range, so the read-back
 *  can be judged by the driver's own contract instead of shape alone. */
function isFullNativeRange(range: VfUndervoltRange | null | undefined): range is VfCurveRange {
  return !!range
    && Number.isFinite(range.voltageMinV) && Number.isFinite(range.voltageMaxV)
    && Number.isFinite(range.freqMinMhz) && Number.isFinite(range.freqMaxMhz)
    && Number.isFinite(range.maxPoints);
}

/**
 * The driver re-solves whole curves against its own origin, so a read-back is
 * judged as a VALID ORDERED NATIVE TABLE, never by a top ± tolerance. The
 * requested point count still has to match (a curve of another length is not
 * this write) and, when the full range is known, every point must sit inside
 * the driver's range/grid and keep the native monotone shape.
 */
function validReadBackCurve(
  curve: VfCurvePoint[] | null | undefined,
  range: VfUndervoltRange | null | undefined,
): curve is VfCurvePoint[] {
  if (!validCurve(curve)) return false;
  return !isFullNativeRange(range) || isValidNativeVfCurve(curve, range);
}

export async function runVfUndervolt(
  api: VfUndervoltApi,
  options: VfUndervoltOptions,
): Promise<VfUndervoltStatus> {
  const pollMs = options.pollMs ?? 1000;
  const abortC = options.abortTemperatureC ?? 85;
  const rows: VfUndervoltRowResult[] = [];
  const status: VfUndervoltStatus = {
    phase: 'running', rows, activeIndex: -1, baselineMeanMhz: null, noiseMhz: null, anchorIndex: null,
    winner: null, winnerMeanMhz: null, voltageDeltaMv: null, voltageMeasured: false,
    boundReached: false, limitFound: false, winnerNote: null,
    profileSaved: false, profileActivated: false, activationStatus: null, activationMessage: null,
    journalCleared: false, restored: false, fatal: null, claim: '', message: 'Starting the VF Undervolt…',
  };
  const makeRows = (plan: ReturnType<typeof buildVfUndervoltPlan>): VfUndervoltRowResult[] => plan.map((row) => ({
    id: row.id, kind: row.kind, offset: row.offset, vramMhz: row.vramMhz, label: row.label,
    state: 'pending', detail: '', meanClockMhz: null, maxClockMhz: null, spreadMhz: null,
    measuredVoltageV: null, voltageDeltaMv: row.voltageDeltaMv ?? null, tempC: null, vramTempC: null,
    samples: 0, artifactChecks: 0, unverified: false, curve: null,
  }));
  const emit = (): void => options.onStatus({
    ...status,
    rows: status.rows.map((row) => ({ ...row, curve: row.curve ? cloneCurve(row.curve) : null })),
    winner: status.winner ? cloneCurve(status.winner) : null,
  });
  const num = (value: unknown): number | null => {
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : null;
  };
  const rowState = (index: number, patch: Partial<VfUndervoltRowResult>): void => {
    if (index < 0 || index >= status.rows.length) return;
    status.rows[index] = { ...status.rows[index], ...patch };
    status.activeIndex = index;
    emit();
  };
  let capture: VfUndervoltCapture | null = null;
  let sessionId: string | null = null;
  let fatal: string | null = null;
  let cancelled = false;
  let applied = false;
  let lastWindow: VfUndervoltWindow | null = null;
  /**
   * The SESSION ended before a window's own duration. This is fatal to the
   * SESSION, not a failed tuple: every later window would poll a dead run, and
   * a fallback tuple validated against it would be fabricated evidence.
   */
  let sessionEnded = false;
  let sessionEndDetail: string | null = null;
  /**
   * The clock the card ACTUALLY reached at stock (the highest peak any baseline
   * window observed). It is the achievable boost ceiling this run can hold, and
   * therefore the reach reference for every tuned row. Null when the baseline
   * produced no usable peak - then reach is honestly "unverified".
   */
  let baselinePeakMhz: number | null = null;
  let laneAdvisory: string | null = null;
  const laneNote = (): string => laneAdvisory ? ' · ' + laneAdvisory : '';
  const noteLane = (sample: VfUndervoltWindow | null): void => {
    if (!sample) return;
    if (sample.sysmanAvailable === false
      || (typeof sample.sysmanError === 'string' && sample.sysmanError.length > 0)) {
      laneAdvisory = SYS_LANE_ADVISORY;
    }
  };
  const poll = async (runId: string): Promise<VfUndervoltWindow | null> => {
    const sample = await api.pollSession(runId).catch(() => null);
    if (sample) lastWindow = sample;
    noteLane(sample);
    return sample;
  };
  const abort = (reason: string): void => { fatal = reason; };

  /**
   * The native stop, with the workload's own accounting interpolated:
   * "workload-error: D3D11 event query read failed (0x887a0005), 0 workload
   * submissions". The reason alone ("aborted") said nothing about WHY.
   */
  const nativeStopCopy = (last: VfUndervoltWindow): string => {
    const parts: string[] = [];
    const reason = typeof last.abortReason === 'string' && last.abortReason.length > 0
      ? last.abortReason : (last.state === 'aborted' ? 'aborted' : 'unknown reason');
    const workloadError = typeof last.workloadError === 'string' && last.workloadError.length > 0
      ? last.workloadError : null;
    parts.push(workloadError === null ? reason : reason + ': ' + workloadError);
    const submits = num(last.workloadSubmits);
    if (submits !== null) {
      parts.push(submits + ' workload submission' + (submits === 1 ? '' : 's'));
    }
    if (last.workloadThreadFinished === true) parts.push('the workload thread had finished');
    const errors = num(last.workloadErrors);
    if (errors !== null && errors > 0) {
      parts.push(errors + ' workload error' + (errors === 1 ? '' : 's'));
    }
    return parts.join(', ');
  };
  const abortedCopy = (last: VfUndervoltWindow): string =>
    'the Stability session aborted (' + nativeStopCopy(last) + ').';

  const diagnose = (input: { clocks: number[]; samples: number; checks: number }): string | null => {
    const last = lastWindow;
    if (!last) return 'the Stability session returned no sample.';
    const reason = String(last.abortReason ?? '');
    // Order by SPECIFICITY: a named native stop or a real counter outranks the
    // generic "the session aborted", and every stop interpolates the native
    // reason instead of replacing it with a bare sentence.
    if (last.wheaAvailable === false) return 'WHEA was unavailable, so the window is not verified.';
    if (Number(last.driverFaultCount ?? 0) > 0 || reason === 'driver-fault') {
      return 'a Display driver fault occurred' + (reason === 'driver-fault' ? ' (driver-fault)' : '') + '.';
    }
    if (Number(last.tdrCount ?? 0) > 0 || reason === 'tdr') {
      return 'a TDR/device-removed event occurred' + (reason === 'tdr' ? ' (tdr)' : '') + '.';
    }
    if (Number(last.artifactErrorCount ?? 0) > 0 || reason === 'artifact-error') {
      const count = Number(last.artifactErrorCount ?? 0);
      return 'a render-integrity mismatch occurred (' + (reason === 'artifact-error' ? 'artifact-error' : 'probe')
        + (count > 0 ? ': ' + count + ' mismatch' + (count === 1 ? '' : 'es') : '') + ').';
    }
    if (Number(last.wheaErrorCount ?? 0) > 0 || reason === 'whea') {
      return 'new WHEA records appeared' + (reason === 'whea' ? ' (whea)' : '') + '.';
    }
    if (reason === 'sysman-reset-required') {
      return 'the Sysman device-health lane required a device reset (sysman-reset-required).';
    }
    if (Number(last.thresholdBreaches ?? 0) > 0) return 'a threshold was breached.';
    const temp = num(last.tempC);
    if (temp !== null && temp > abortC) return 'the GPU reached ' + temp + ' °C.';
    if (reason === 'gpu-temperature') {
      return 'the GPU reached the thermal abort limit'
        + (temp === null ? '' : ' (' + temp + ' °C)') + ' (gpu-temperature).';
    }
    if (reason.startsWith('sysman-')) return 'the Sysman device-health lane reported ' + reason + '.';
    if (reason.length > 0 || (last.state ?? '') === 'aborted') return abortedCopy(last);
    if (input.clocks.length === 0) return 'no clock samples were collected.';
    if (input.samples <= 0) return 'the window produced no sample.';
    return null;
  };

  /**
   * The REQUESTED lift point: the frequency the requested payload asks of the
   * rung the walk tuned (never the applied read-back, which the driver may have
   * normalized).
   */
  const reachRungOf = (requested: VfCurvePoint[] | null | undefined): number | null =>
    requested && status.anchorIndex !== null
      ? vfUndervoltReachMhz(requested, status.anchorIndex) : null;

  /**
   * The window's evidence for a PASS — never a silent one.
   *
   * Three gates, each a strictness lesson from a green run that proved nothing:
   * - COVERAGE: a window with no render-integrity check is unproven;
   * - LOAD: no unique-DRAM throughput evidence (or under the Auto-OC 50 GB/s
   *   floor while the GPU is busy) means the workload was not stressing the GPU;
   * - REACH: the peak clock must have reached the ACHIEVABLE reference - the
   *   lower of the requested lift point and the baseline window's own peak -
   *   within VF_UNDERVOLT_REACH_TOLERANCE_MHZ. A curve point ABOVE the card's
   *   boost ceiling can never be hit, so it is not the bar; a window that
   *   cannot hold the clock the card reaches at stock is not credited.
   */
  const coverageVerdict = (input: {
    samples: number;
    checks: number;
    maxClockMhz: number | null;
    stress: AutoOcStressEvidence;
    /** Set by every TUNED row (candidate, VRAM, retest, validation): the
     *  REQUESTED curve's frequency at the tuned rung (null when unknown).
     *  Absent on baseline rows, whose clock is the reference itself. */
    requestedRungMhz?: number | null;
  }): { ok: boolean; blocking: string | null } => {
    const blocking: string[] = [];
    if (input.samples > 0 && input.checks <= 0) {
      blocking.push('Coverage: unverified (the probe recorded no artifact check).');
    }
    if (input.stress.bytesPerSec === null) {
      blocking.push('Load: unverified (the host published no workload throughput, so the GPU load is unproven).');
    } else if (input.stress.collapsed) {
      blocking.push('Load: unverified (' + input.stress.summary + ') — under the '
        + Math.round(AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC / 1e9) + ' GB/s unique floor.');
    }
    if (input.requestedRungMhz !== undefined) {
      // The achievable reference: what the card ACTUALLY reached at stock.
      if (baselinePeakMhz === null) {
        blocking.push('Reach: unverified (the baseline window produced no peak clock, so the achievable boost cannot be checked).');
      } else {
        const reach = vfUndervoltReachTargetMhz(input.requestedRungMhz, baselinePeakMhz);
        if (reach !== null && input.maxClockMhz !== null
          && input.maxClockMhz < reach - VF_UNDERVOLT_REACH_TOLERANCE_MHZ) {
          blocking.push('Reach: unverified (the window peaked at ' + Math.round(input.maxClockMhz)
            + ' MHz, under the achievable ' + Math.round(reach) + ' MHz − '
            + VF_UNDERVOLT_REACH_TOLERANCE_MHZ + ' MHz).');
        }
      }
    }
    return { ok: blocking.length === 0, blocking: blocking.length === 0 ? null : blocking.join(' ') };
  };

  /** "3 checks · 1.2 checks/s · 180 GB/s unique". */
  const evidenceCopy = (checks: number, stress: AutoOcStressEvidence): string =>
    checks + (checks === 1 ? ' check' : ' checks') + ' · ' + stress.summary;

  /** A reason as a complete clause (one trailing period, never doubled). */
  const clause = (text: string | null | undefined): string => {
    const trimmed = String(text ?? '').trim();
    if (trimmed.length === 0) return '';
    return /[.!?]$/.test(trimmed) ? trimmed : trimmed + '.';
  };

  const hardFailure = (): boolean => {
    const last = lastWindow;
    if (!last) return false;
    // Hardware evidence is never papered over: a TDR/device-removed, a driver
    // fault, a WHEA record or any Sysman reset/degradation aborts the run.
    if (Number(last.driverFaultCount ?? 0) > 0 || Number(last.tdrCount ?? 0) > 0) return true;
    if (Number(last.wheaErrorCount ?? 0) > 0) return true;
    const reason = String(last.abortReason ?? '');
    return last.state === 'aborted'
      && (reason === 'tdr' || reason === 'driver-fault' || reason === 'whea'
        || reason === 'device-removed' || reason.startsWith('sysman-'));
  };

  /**
   * Whether ONE baseline window may be retried. Only the slow-window class
   * (workload-hung/stalled/error) qualifies, and only while no counter shows a
   * real host fault: a TDR, a driver fault, an artifact mismatch, a WHEA
   * record or a Sysman reset requirement still fails the run immediately.
   */
  const retryEligible = (): boolean => {
    const last = lastWindow;
    if (!last) return false;
    if (last.wheaAvailable === false) return false;
    if (Number(last.driverFaultCount ?? 0) > 0 || Number(last.tdrCount ?? 0) > 0) return false;
    if (Number(last.artifactErrorCount ?? 0) > 0 || Number(last.wheaErrorCount ?? 0) > 0) return false;
    const reason = String(last.abortReason ?? '');
    if (reason.startsWith('sysman-')) return false;
    return last.state === 'aborted' && isAutoOcRetryableWindowAbortReason(reason);
  };
  const runWindow = async (seconds: number, label: string, soft = false): Promise<{
    meanClockMhz: number | null; maxClockMhz: number | null; spreadMhz: number | null;
    measuredVoltageV: number | null; tempC: number | null; vramTempC: number | null;
    samples: number; artifactChecks: number; stress: AutoOcStressEvidence; elapsedMs: number;
    fatal: string | null; hard: boolean; cancelled: boolean;
  }> => {
    const clocks: number[] = [];
    const volts: number[] = [];
    const temps: number[] = [];
    const vramTemps: number[] = [];
    let baseSamples: number | null = null;
    let baseChecks: number | null = null;
    let baseBytes: number | null = null;
    let latestBytes: number | null = null;
    let publishedBytesPerSec: number | null = null;
    let samples = 0;
    let checks = 0;
    let terminalAt: number | null = null;
    const startedAt = api.now();
    const windowStartedAtWall = Date.now();
    const deadline = startedAt + seconds * 1000;
    // The host clamps a run's duration UP to its own minimum (10 s) and can
    // publish the terminal status after this window's deadline. Keep polling
    // through a short grace: `poll()` keeps the last sample (the terminal one,
    // when it arrives) in `lastWindow`, so the window's verdict is the native
    // verdict instead of a stale "running" snapshot.
    const cutoff = deadline + VF_UNDERVOLT_TERMINAL_GRACE_MS;
    while (api.now() < cutoff) {
      if (options.isCancelled()) { cancelled = true; break; }
      await options.sleep(pollMs);
      const sample = await poll(sessionId ?? '');
      if (!sample) continue;
      const state = sample.state ?? 'running';
      if (baseSamples === null) baseSamples = Number(sample.sampleCount ?? 0);
      if (baseChecks === null) baseChecks = Number(sample.artifactChecks ?? 0);
      const clock = num(sample.gpuClockMhz);
      if (clock !== null) clocks.push(clock);
      const volt = num(sample.gpuVoltageV);
      if (volt !== null) volts.push(volt);
      const temp = num(sample.tempC);
      if (temp !== null) temps.push(temp);
      const vramTemp = num(sample.vramTempC);
      if (vramTemp !== null) vramTemps.push(vramTemp);
      const bytes = num(sample.workloadUniqueBytes);
      if (baseBytes === null) baseBytes = bytes;
      if (bytes !== null) latestBytes = bytes;
      const published = num(sample.workloadUniqueBytesPerSec);
      if (published !== null) publishedBytesPerSec = published;
      samples = Math.max(0, Number(sample.sampleCount ?? 0) - baseSamples);
      checks = Math.max(0, Number(sample.artifactChecks ?? 0) - baseChecks);
      if (state !== 'running') { terminalAt = api.now(); break; }
    }
    const elapsedMs = Math.max(0, api.now() - startedAt);
    // A terminal BEFORE this window's own duration is not evidence for it: the
    // host ended the session early (a refused workload, a shorter run than the
    // journal asked for). Only a full-length window may validate anything. The
    // caller decides what that means: Undervolt treats it as a soft CANDIDATE
    // failure and replaces the dead session (hard evidence still aborts).
    // The host's own reported end time wins when it published one; the poll
    // clock is the fallback.
    const reportedEndMs = (() => {
      const raw = typeof lastWindow?.endedAt === 'string' ? Date.parse(lastWindow.endedAt) : Number.NaN;
      return Number.isFinite(raw) && raw >= windowStartedAtWall ? raw : null;
    })();
    const observedEndMs = reportedEndMs !== null
      ? reportedEndMs - windowStartedAtWall
      : terminalAt !== null ? terminalAt - startedAt : null;
    const endedEarly = observedEndMs !== null && observedEndMs < seconds * 1000;
    // The window's load evidence. The rate is derived from the CUMULATIVE
    // counter's delta so a long shared session cannot lend this window another
    // window's traffic; the published since-start rate is the named fallback.
    const stress = autoOcStressEvidence({
      uniqueBytes: baseBytes !== null && latestBytes !== null
        ? Math.max(0, latestBytes - baseBytes) : null,
      elapsedMs,
      publishedBytesPerSec,
      checksPerSec: elapsedMs > 0 ? checks / (elapsedMs / 1000) : null,
    });
    const health = diagnose({ clocks, samples, checks });
    const early = endedEarly
      ? 'the Stability session ended after '
        + Math.max(0, Math.round((observedEndMs ?? 0) / 1000))
        + ' s of the required ' + seconds + ' s window, so this window is not evidence.'
      : null;
    if (endedEarly) {
      // Sticky: a session that ended early cannot host any later window.
      sessionEnded = true;
      sessionEndDetail = sessionEndDetail ?? (label + ': ' + early);
    }
    const verdict = health ?? early;
    const hard = health ? hardFailure() : false;
    if (verdict && !soft) abort(label + ': ' + verdict);
    return {
      meanClockMhz: mean(clocks), maxClockMhz: max(clocks),
      spreadMhz: clocks.length > 1 ? Math.round((Math.max(...clocks) - Math.min(...clocks)) * 10) / 10 : null,
      measuredVoltageV: mean(volts), tempC: mean(temps), vramTempC: mean(vramTemps),
      samples, artifactChecks: checks, stress, elapsedMs,
      fatal: verdict, hard, cancelled,
    };
  };
  /**
   * The driver's re-solve is ADOPTED, never re-gated here.
   *
   * The native `apply_vf_curve` owns the contract: it refuses only an upward
   * resolve beyond `VF_SEARCH_ADOPTION_MHZ` (50) and adopts downward/normalized
   * curves with `driverAdjusted`. The renderer must therefore accept any
   * valid ORDERED native read-back of the requested count whose verdict is not
   * an upward refusal/error - a top ± 50 equality check would reject the
   * driver's own legal solution. The candidate's fate is the reach check
   * against the REQUESTED rung, which runs in the window stage.
   */
  const applyCurve = async (
    requested: VfCurvePoint[],
    previous: VfCurvePoint[],
    label: string,
  ): Promise<VfUndervoltAppliedCurve | null> => {
    const curve = clampCurve(requested, capture?.range ?? null);
    if (!validCurve(curve)) { abort('the built curve is not a valid native curve.'); return null; }
    if (vfIsVoltageOnlyWrite(curve, previous)) {
      abort('refusing "' + label + '": the payload changes only voltages and no per-point frequency.');
      return null;
    }
    await api.journal({ phase: 'applying', stage: 'vf', label, requested: curve, verified: null });
    const result = await api.applyCurve(curve, previous);
    const activationVerdict = result.activationVerdict ?? null;
    const topDeltaMhz = typeof result.topDeltaMhz === 'number' && Number.isFinite(result.topDeltaMhz)
      ? Number(result.topDeltaMhz) : null;
    const maxFrequencyDeltaMhz = typeof result.maxFrequencyDeltaMhz === 'number'
      && Number.isFinite(result.maxFrequencyDeltaMhz) ? Number(result.maxFrequencyDeltaMhz) : null;
    const driverAdjusted = result.driverAdjusted === true;
    // A silent no-op (code 'driver-noop' or the silentNoop flag) is NOT a
    // refusal: the driver kept the LIVE curve, so the requested draft is kept
    // and the caller reports "no change / ignored edit" instead of aborting.
    const ignored = result.code === 'driver-noop' || result.silentNoop === true;
    if (!result.ok && !ignored) {
      // A genuine native error - including the upward > 50 MHz refusal - fails
      // the apply. This is the ONLY refusal class the runner owns.
      const detail = [result.code ?? 'no code', result.message ?? null].filter((part): part is string => !!part).join(': ');
      abort('the driver refused "' + label + '" (' + detail + ').');
      return null;
    }
    if (activationVerdict === 'refused-upward' || result.code === 'readback-upward') {
      abort('the driver refused "' + label + '": its resolved top is above the requested top by more than the '
        + '50 MHz adoption allowance.');
      return null;
    }
    const readBack = result.readBackCurve ?? await api.readCurve().catch(() => null);
    if (!validReadBackCurve(readBack, capture?.range ?? null) || readBack.length !== curve.length) {
      const observed = Array.isArray(readBack) ? readBack.length + ' points' : 'no curve';
      abort('the read-back of "' + label + '" is not a valid native curve ('
        + observed + ', expected ' + curve.length + ').');
      return null;
    }
    if (!ignored) {
      await api.journal({ phase: 'soaking', stage: 'vf', label, requested: curve, verified: readBack });
    }
    return {
      curve: cloneCurve(readBack), activationVerdict, topDeltaMhz, maxFrequencyDeltaMhz,
      driverAdjusted, ignored, message: result.message ?? null,
    };
  };

  /** Name the driver's own solution on a row instead of hiding it. */
  const reSolveCopy = (applied: VfUndervoltAppliedCurve): string => {
    if (!applied.driverAdjusted) return '';
    const parts: string[] = [];
    if (applied.topDeltaMhz !== null) {
      parts.push('top ' + (applied.topDeltaMhz > 0 ? '+' : '') + applied.topDeltaMhz + ' MHz');
    }
    if (applied.maxFrequencyDeltaMhz !== null) {
      parts.push('max ' + applied.maxFrequencyDeltaMhz + ' MHz per point');
    }
    return ' The driver re-solved the curve'
      + (parts.length > 0 ? ' (' + parts.join(', ') + ')' : '') + '.';
  };

  try {
    capture = await api.capture();
    const stock = cloneCurve(capture.stock);
    if (!validCurve(stock) || !validCurve(capture.live) || !capture.deviceKey) {
      throw new Error('the VF capture is not valid for this device.');
    }
    const offsetV = Number(capture.baseline?.gpuVoltOffsetV ?? 0);
    if (Number.isFinite(offsetV) && Math.abs(offsetV) > 1e-9) {
      throw new Error('the core voltage offset must be zero before Undervolt.');
    }
    const vramPlan = planVramStage(capture.vram ?? { supported: false, current: null, range: null });
    const vramSteps = vramPlan.skipReason === null ? vramPlan.steps : [];
    const plan = buildVfUndervoltPlan(VF_UNDERVOLT_MAX_CANDIDATES, vramSteps);
    status.rows = makeRows(plan);
    const sessionSeconds = vfUndervoltSessionSeconds(VF_UNDERVOLT_MAX_CANDIDATES, vramSteps.length);
    // One probe per submission, the cadence the Auto-OC VRAM stage asks for:
    // the 60 s combined validation must carry checks, and the native readback
    // is already bounded to 1500 ms, so this costs no extra reads on a fast
    // workload while guaranteeing a check inside a slow one.
    const startSessionWithProbes = (): Promise<string> =>
      api.startSession(sessionSeconds, { probeInterval: VF_UNDERVOLT_PROBE_INTERVAL });
    /**
     * Start a FRESH session after the host ended the previous one (an early
     * terminal). The per-session budget re-arms; the run's shared retest
     * allowance does not.
     */
    const restartSession = async (): Promise<void> => {
      if (sessionId) { try { await api.cancelSession(sessionId); } catch { /* already final */ } }
      fatal = null;
      lastWindow = null;
      sessionEnded = false;
      sessionEndDetail = null;
      sessionId = await startSessionWithProbes();
    };
    /** The next stage needs a LIVE session: a terminal window ended the host
     *  run, so replace it before VRAM/validation. */
    const ensureLiveSession = async (): Promise<void> => {
      if (sessionEnded || (lastWindow !== null && lastWindow.state !== 'running')) {
        await restartSession();
      }
    };
    sessionId = await startSessionWithProbes();
    emit();

    const expectedSamples = Math.max(2, Math.floor((VF_UNDERVOLT_WINDOW_SEC * 1000) / pollMs) - 2);
    const firstBaseline = await (async (): Promise<VfUndervoltRowResult> => {
      rowState(0, { state: 'running', detail: 'Measuring the sustained baseline…' });
      let measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 1');
      let retriedAfterSlowWindow = false;
      let retryReason: string | null = null;
      if (measured.fatal && !measured.cancelled && !measured.hard && retryEligible()) {
        // The slow-window class says the WINDOW never stressed the GPU, not
        // that the setting is bad: cancel the dead session, start a fresh one
        // and run baseline 1 exactly ONCE more. Hard faults (TDR, driver
        // fault, artifact, WHEA, Sysman) never reach this branch.
        retriedAfterSlowWindow = true;
        retryReason = measured.fatal;
        rowState(0, { state: 'running', detail: 'Slow window; retrying the baseline once on a fresh session…' });
        if (sessionId) { try { await api.cancelSession(sessionId); } catch { /* already final */ } }
        // The rejected window's verdict is replaced by the retry's, not carried
        // into it: only the retry's own result can end the run.
        fatal = null;
        lastWindow = null;
        // The retry runs on a FRESH session, so a dead session's verdict does
        // not carry into it.
        sessionEnded = false;
        sessionEndDetail = null;
        sessionId = await startSessionWithProbes();
        measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 1');
      }
      if (measured.fatal) {
        rowState(0, { state: 'failed', ...measured, detail: measured.fatal });
        throw new Error(measured.fatal);
      }
      if (measured.cancelled) {
        cancelled = true;
        rowState(0, { state: 'failed', ...measured, detail: 'Cancelled during the baseline window.' });
        throw new Error('cancelled');
      }
      const spread = measured.spreadMhz ?? 0;
      const coverage = coverageVerdict({
        samples: measured.samples, checks: measured.artifactChecks,
        maxClockMhz: measured.maxClockMhz, stress: measured.stress,
      });
      status.rows[0] = {
        ...status.rows[0], ...measured, state: coverage.ok ? 'passed' : 'unverified',
        unverified: !coverage.ok,
        label: 'Baseline (noise ±' + Math.round(spread) + ' MHz)',
        detail: (retriedAfterSlowWindow
          ? 'Baseline window retried after a slow window: ' + retryReason + ' '
          : '')
          + (coverage.ok
            ? 'Baseline window recorded (' + evidenceCopy(measured.artifactChecks, measured.stress) + ').'
            : 'Baseline window recorded, but it is not verified: ' + coverage.blocking),
      };
      emit();
      return status.rows[0];
    })();
    const b0 = firstBaseline.meanClockMhz;
    if (b0 === null) throw new Error('no baseline clock was measured.');
    const firstNoisy = (firstBaseline.spreadMhz ?? 0) > 25
      || firstBaseline.samples < expectedSamples;
    let secondBaseline: VfUndervoltRowResult | null = null;
    if (firstNoisy) {
      status.rows.splice(1, 0, {
        id: 'baseline-2', kind: 'baseline', offset: null, vramMhz: null,
        label: 'Baseline 2 (noise retry)', state: 'pending', detail: '',
        meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
        voltageDeltaMv: null, tempC: null, vramTempC: null, samples: 0, artifactChecks: 0,
        unverified: false, curve: null,
      });
      rowState(1, { state: 'running', detail: 'Noise retry: measuring the baseline again…' });
      const measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 2');
      if (measured.fatal) {
        rowState(1, { state: 'failed', ...measured, detail: measured.fatal });
        throw new Error(measured.fatal);
      }
      if (measured.cancelled) {
        cancelled = true;
        rowState(1, { state: 'failed', ...measured, detail: 'Cancelled during the noise retry.' });
        throw new Error('cancelled');
      }
      const coverage = coverageVerdict({
        samples: measured.samples, checks: measured.artifactChecks,
        maxClockMhz: measured.maxClockMhz, stress: measured.stress,
      });
      status.rows[1] = {
        ...status.rows[1], ...measured, state: coverage.ok ? 'passed' : 'unverified',
        unverified: !coverage.ok,
        label: 'Baseline 2 (noise retry)',
        detail: coverage.ok
          ? 'Noise retry recorded (' + evidenceCopy(measured.artifactChecks, measured.stress) + ').'
          : 'Noise retry recorded, but it is not verified: ' + coverage.blocking,
      };
      secondBaseline = status.rows[1];
      emit();
    }
    // The achievable boost ceiling: the best peak the card managed at STOCK on
    // this run/workload (both baseline windows count).
    const baselinePeaks = [firstBaseline.maxClockMhz, secondBaseline?.maxClockMhz ?? null]
      .filter((value): value is number => typeof value === 'number' && Number.isFinite(value));
    baselinePeakMhz = baselinePeaks.length > 0 ? Math.max(...baselinePeaks) : null;
    const b1 = secondBaseline?.meanClockMhz ?? null;
    const obs0 = b1 === null ? b0 : (b0 + b1) / 2;
    const band = b1 === null
      ? Math.max(50, firstBaseline.spreadMhz ?? 0)
      : Math.max(50, Math.abs(b0 - b1), firstBaseline.spreadMhz ?? 0, secondBaseline?.spreadMhz ?? 0);
    const baselineRows = firstNoisy ? 2 : 1;
    status.baselineMeanMhz = obs0;
    status.noiseMhz = band;
    const anchor = vfUndervoltAnchor(stock, obs0);
    status.anchorIndex = anchor;
    const candidates = vfUndervoltCandidatesFor(stock, anchor, capture.range, obs0);
    if (candidates.length === 0) throw new Error('No rung below the anchor has a next-rung clock to lift to.');
    emit();

    type Best = {
      /** The applied/read-back curve of the accepted tuple. */
      curve: VfCurvePoint[];
      /** The payload that run REQUESTED (the reach target's source). */
      requested: VfCurvePoint[];
      mean: number; deltaMv: number; measured: boolean; targetMv: number;
    };
    const passing: Best[] = [];
    let best: Best | null = null;
    /**
     * The curve the run CONTINUES with after a soft candidate failure: the
     * last PASSING candidate, or the captured stock curve when none passed.
     * The failing candidate is already live, so this is a verified step-back -
     * never a new tuning claim.
     */
    const restoreAcceptedUv = async (): Promise<Best> => {
      const curve = best?.curve ?? stock;
      const live = await api.readCurve().catch(() => null);
      if (!live || !vfRestoreMatches(live, curve)) {
        const applied = await applyCurve(curve, live ?? capture?.live ?? stock, best ? 'UV step-back' : 'stock UV');
        if (!applied) throw new Error(fatal ?? 'the accepted UV curve could not be applied.');
        // A silent no-op is only acceptable when the driver ALSO reports the
        // accepted curve as live: otherwise the step-back did not happen.
        if (applied.ignored && !vfRestoreMatches(applied.curve, curve)) {
          throw new Error('the driver ignored the step-back to the accepted UV curve.');
        }
      }
      if (best) return best;
      best = { curve: stock, requested: stock, mean: obs0, deltaMv: 0, measured: false, targetMv: 0 };
      return best;
    };
    /**
     * Same-tuple retests spent (candidate, VRAM step and validation share it).
     * The session budget is computed from this allowance, so the runner must
     * never exceed it: past the allowance a coverage-only failure is rejected
     * without another window.
     */
    let retestsUsed = 0;
    const canRetest = (): boolean => retestsUsed < VF_UNDERVOLT_MAX_RETESTS;
    const retestCandidate = async (start: Best | null, live: VfCurvePoint[] | null): Promise<Best | null> => {
      let candidate = start;
      for (let attempt = 0; attempt < 3 && candidate; attempt += 1) {
        const applied = await applyCurve(candidate.curve, live ?? capture!.live, 'step-back');
        if (!applied || fatal) throw new Error(fatal ?? 'the UV step-back did not verify.');
        if (applied.ignored && !vfRestoreMatches(applied.curve, candidate.curve)) {
          throw new Error('the driver ignored the UV step-back.');
        }
        const label = 'UV −' + candidate.targetMv + ' mV';
        const row = status.rows.length;
        status.rows.push({
          id: 'retest-' + row, kind: 'validation', offset: null, vramMhz: null,
          label: 'Retest 60 s · ' + label, state: 'running', detail: '',
          meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
          voltageDeltaMv: candidate.deltaMv, tempC: null, vramTempC: null, samples: 0,
          artifactChecks: 0, unverified: false, curve: applied.curve,
        });
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'retest', true);
        if (sessionEnded) throw new Error(sessionEndDetail ?? 'the Stability session ended during the retest.');
        const holds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const coverage = coverageVerdict({
          samples: retest.samples, checks: retest.artifactChecks,
          maxClockMhz: retest.maxClockMhz, stress: retest.stress,
          requestedRungMhz: reachRungOf(candidate.requested),
        });
        const ok = !retest.fatal && !retest.cancelled && holds && coverage.ok;
        status.rows[row] = {
          ...status.rows[row], ...retest,
          state: ok ? 'passed' : retest.fatal || !holds ? 'failed' : 'unverified',
          unverified: !ok && !retest.fatal && holds,
          curve: applied.curve,
          detail: retest.fatal ? retest.fatal
            : !holds ? 'The reverted candidate lost the stock clock during the 60 s retest.'
              : coverage.ok
                ? 'Retest held the stock clock (' + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                : 'The reverted candidate is not verified: ' + coverage.blocking,
        };
        emit();
        if (retest.cancelled) { cancelled = true; throw new Error('cancelled'); }
        if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the UV retest.');
        if (ok) return candidate;
        passing.pop();
        candidate = passing.length > 1 ? passing[passing.length - 2] : null;
      }
      return null;
    };
    let candidateRow = baselineRows;
    let stoppedByLimit = false;
    let walkBound = false;
    for (const candidate of candidates) {
      if (options.isCancelled()) { cancelled = true; break; }
      const index = candidateRow;
      candidateRow += 1;
      if (index >= baselineRows + VF_UNDERVOLT_MAX_CANDIDATES) { walkBound = true; break; }
      rowState(index, { state: 'running', curve: candidate.curve, detail: 'Applying UV candidate…' });
      const live = await api.readCurve().catch(() => null);
      const applied = await applyCurve(candidate.curve, live ?? capture.live, 'UV −' + candidate.targetMv + ' mV');
      if (!applied || fatal) { rowState(index, { state: 'failed', detail: fatal ?? 'the curve was not applied.' }); break; }
      if (applied.ignored) {
        // The driver kept the LIVE curve: this edit was IGNORED, not refused.
        // Keep the requested draft on the row and continue the walk to the
        // next candidate - never fail the run for a no-op.
        rowState(index, {
          // Not a pass and not "not tested": the edit was acknowledged and
          // IGNORED. 'unverified' keeps the row visible (a 'skipped' candidate
          // row is filtered out of the final table).
          state: 'unverified', unverified: true,
          curve: candidate.curve,
          detail: 'No change / ignored edit: '
            + clause(applied.message ?? 'the driver reported the requested curve as unchanged.')
            + ' The requested draft was kept; the walk continues.',
        });
        continue;
      }
      const effective = applied.curve;
      await options.sleep(VF_UNDERVOLT_SETTLE_SEC * 1000);
      const window = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'UV −' + candidate.targetMv + ' mV', true);
      if (window.hard) {
        // HARD (TDR/device-removed, driver-fault, WHEA, Sysman): abort/revert.
        rowState(index, { ...window, state: 'failed', detail: window.fatal ?? 'a hard hardware event ended the UV walk.' });
        throw new Error(window.fatal ?? 'a hard hardware event ended the UV walk.');
      }
      if (sessionEnded) {
        // A soft early session end is a CANDIDATE failure, not a run failure:
        // name the real reason, keep the last passing candidate, stop the
        // ladder and continue on a fresh session (the host ended this one).
        rowState(index, {
          ...window, state: 'failed',
          detail: sessionEndDetail ?? window.fatal ?? 'the Stability session ended before this window completed.',
        });
        stoppedByLimit = true;
        await restartSession();
        break;
      }
      if (window.fatal) {
        // Soft health (artifact/WHEA) is step-local. Revert exactly one
        // candidate and retest that tuple for 60 s; repeat one more step if
        // the retest fails, then continue to VRAM on the confirmed value.
        rowState(index, { ...window, state: 'failed', detail: window.fatal });
        const retestedBest = await retestCandidate(best, effective);
        if (retestedBest) best = retestedBest;
        // A soft failure never aborts the run: keep the last passing candidate
        // (or stock) and continue to the VRAM stage + combined validation.
        stoppedByLimit = true;
        await ensureLiveSession();
        break;
      }
      const reference = window.meanClockMhz ?? obs0;
      const measuredDelta = window.measuredVoltageV !== null
        ? (vfStockVoltageAtMv(stock, reference) ?? 0) - Math.round(window.measuredVoltageV * 1000)
        : null;
      const derivedDelta = vfDerivedVoltageDeltaMv(stock, effective, reference);
      // The table difference is authoritative for the monotone walk; the
      // measured sensor is reported only when it agrees with the table.
      const delta = derivedDelta ?? measuredDelta;
      const measured = measuredDelta !== null && derivedDelta !== null
        && Math.abs(measuredDelta - derivedDelta) <= 5;
      const maintains = window.meanClockMhz !== null && window.meanClockMhz >= obs0 - band;
      const coverage = coverageVerdict({
        samples: window.samples, checks: window.artifactChecks,
        maxClockMhz: window.maxClockMhz, stress: window.stress,
        requestedRungMhz: reachRungOf(candidate.curve),
      });
      const holdsAndLowers = !window.fatal && !window.cancelled && maintains
        && delta !== null && delta > 0;
      const passed = holdsAndLowers && coverage.ok;
      status.rows[index] = {
        ...status.rows[index], ...window, curve: effective, voltageDeltaMv: delta,
        measuredVoltageV: measured ? window.measuredVoltageV : null,
        state: window.fatal || window.cancelled ? 'failed' : passed ? 'passed'
          : holdsAndLowers ? 'unverified' : 'failed',
        unverified: holdsAndLowers && !coverage.ok,
        detail: window.fatal ? window.fatal
          : !maintains ? 'Lost the stock clock by more than the noise band; the walk stops.'
            : delta === null ? 'No voltage effect could be measured or derived; the walk stops.'
              : delta <= 0 ? 'No voltage reduction; the walk stops.'
                : !coverage.ok ? 'The candidate is not verified: ' + coverage.blocking
                  : (() => {
                    const lift = vfCurveLiftCopy(stock, effective);
                    return (lift ? lift + '. ' : '')
                      + 'Held the stock clock at ' + Math.abs(delta) + ' mV less'
                      + (measured ? ' (measured)' : ' (derived)')
                      + (candidate.bestAvailable ? ' — best available step.' : '.')
                      + ' (' + evidenceCopy(window.artifactChecks, window.stress) + ')'
                      + reSolveCopy(applied)
                  })(),
      };
      emit();
      if (window.fatal) { break; }
      if (window.cancelled) { cancelled = true; break; }
      if (!maintains || delta === null || delta <= 0) {
        // A clock-drop candidate also reverts one step and gets the 60 s
        // retest before the walk ends.
        const retestedBest = await retestCandidate(best, effective);
        if (retestedBest) best = retestedBest;
        stoppedByLimit = true;
        break;
      }
      if (!coverage.ok && !canRetest()) {
        // The allowance is spent: the candidate is rejected WITHOUT another
        // window (the budget proves the session cannot host one more).
        rowState(index, {
          state: 'unverified', unverified: true,
          detail: 'The candidate is not verified: ' + coverage.blocking
            + ' The run has spent its same-tuple retests.',
        });
        const retestedBest = await retestCandidate(best, effective);
        if (retestedBest) best = retestedBest;
        stoppedByLimit = true;
        break;
      }
      if (!coverage.ok && canRetest()) {
        // A window can miss its probe/load/reach evidence without the setting
        // being bad. One 60 s retest of the SAME tuple decides; only a retest
        // that still lacks evidence rejects the candidate.
        retestsUsed += 1;
        const retestRow = status.rows.length;
        status.rows.push({
          id: 'coverage-retest-' + retestRow, kind: 'validation', offset: null, vramMhz: null,
          label: 'Retest 60 s · coverage · UV −' + candidate.targetMv + ' mV', state: 'running', detail: '',
          meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
          voltageDeltaMv: delta, tempC: null, vramTempC: null, samples: 0,
          artifactChecks: 0, unverified: false, curve: candidate.curve,
        });
        emit();
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'coverage retest', true);
        const retestCoverage = coverageVerdict({
          samples: retest.samples, checks: retest.artifactChecks,
          maxClockMhz: retest.maxClockMhz, stress: retest.stress,
          requestedRungMhz: reachRungOf(candidate.curve),
        });
        const retestHolds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const retestOk = !retest.fatal && !retest.cancelled && retestHolds && retestCoverage.ok;
        status.rows[retestRow] = {
          ...status.rows[retestRow], ...retest, curve: candidate.curve, voltageDeltaMv: delta,
          state: retestOk ? 'passed' : retest.fatal || !retestHolds ? 'failed' : 'unverified',
          unverified: !retestOk && !retest.fatal && retestHolds,
          detail: retest.fatal ? retest.fatal
            : !retestHolds ? 'The candidate lost the stock clock during the 60 s coverage retest.'
              : retestCoverage.ok
                ? 'The coverage retest held the stock clock (' + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                : 'The 60 s retest still lacks evidence: ' + retestCoverage.blocking,
        };
        emit();
        if (retest.cancelled) { cancelled = true; throw new Error('cancelled'); }
        if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the UV coverage retest.');
        if (!retestOk) {
          rowState(index, { state: 'unverified', unverified: true,
            detail: 'The candidate is not verified: ' + coverage.blocking
              + ' A 60 s retest did not add the missing evidence.' });
          const retestedBest = await retestCandidate(best, effective);
          if (retestedBest) best = retestedBest;
          stoppedByLimit = true;
          await ensureLiveSession();
          break;
        }
        rowState(index, { detail: status.rows[index].detail + ' A 60 s retest confirmed it ('
          + evidenceCopy(retest.artifactChecks, retest.stress) + ').' });
      }
      // The walk goes k*, k*−1, ...: every passing candidate replaces the
      // previous one, so the DEEPEST passing candidate wins. A failure stops
      // the walk and leaves the previous (shallower) candidate in place.
      best = {
        curve: effective, requested: candidate.curve, mean: window.meanClockMhz as number,
        deltaMv: delta, measured, targetMv: candidate.targetMv,
      };
      passing.push(best);
      if (Math.abs(delta) >= VF_UNDERVOLT_TARGET_MV) { walkBound = true; break; }
    }
    status.boundReached = !stoppedByLimit && (walkBound || candidateRow >= baselineRows + candidates.length
      || candidates.length < VF_UNDERVOLT_MAX_CANDIDATES);
    status.limitFound = stoppedByLimit;
    const failedCandidate = stoppedByLimit ? candidates[passing.length] : null;
    status.winnerNote = stoppedByLimit
      ? 'Deepest tested: ' + passing.length + ' candidates; limit found at −'
        + (failedCandidate?.targetMv ?? '') + ' mV.'
      : 'Deepest tested: ' + passing.length + ' candidates; the walk bound was reached.';
    for (let index = candidateRow; index < baselineRows + VF_UNDERVOLT_MAX_CANDIDATES; index += 1) {
      if (status.rows[index]?.state === 'pending') {
        rowState(index, { state: 'skipped', detail: 'No further rung below the anchor.' });
      }
    }
    // A soft ladder stop continues with the last PASSING candidate, or the
    // captured STOCK curve when none passed. The failing candidate is already
    // live, so restore the accepted tuple before the VRAM stage.
    const hadPassing = passing.length > 0;
    best = await restoreAcceptedUv();
    if (!hadPassing) {
      status.winnerNote = 'No Undervolt candidate held the stock clock; stock UV (0 mV) is kept.';
    }
    if (cancelled) throw new Error('cancelled');
    if (fatal) throw new Error(fatal);

    // VRAM stage: the same 25 MHz steps as the other modes, on this flow's
    // own 24 s evidence window (the shared VF_UNDERVOLT_WINDOW_SEC).
    const vramRowStart = baselineRows + VF_UNDERVOLT_MAX_CANDIDATES;
    const vramStock = Number(vramPlan.current ?? capture.vramMhz ?? 0);
    const vramStep = Math.max(1, Number(vramPlan.stepSize ?? AUTO_OC_VRAM_STEP_MHZ));
    const capturedVram = typeof capture.vramMhz === 'number' && Number.isFinite(capture.vramMhz)
      ? capture.vramMhz : null;
    const vramStart = capturedVram ?? vramStock;
    const VRAM_TOLERANCE_MHZ = 0.5;
    const vramMatches = (observed: number | null, expected: number | null): boolean =>
      observed !== null && expected !== null
        && Number.isFinite(observed) && Number.isFinite(expected)
        && Math.abs(observed - expected) <= VRAM_TOLERANCE_MHZ;
    /**
     * VRAM is TRACKED only when this host can WRITE and READ it back AND the
     * run has a finite value for it: Number(null) is 0, which used to make a
     * VF-only host demand a fabricated 0 MHz read-back.
     */
    const vramTracked = (vramSteps.length > 0 || capturedVram !== null)
      && typeof api.applyVram === 'function' && typeof api.readVram === 'function';
    /** The last value a 24 s window PROVED. Only a verified write moves it. */
    let lastGoodVram = vramStart;
    let vramStopped = false;
    /**
     * Write one VRAM value and require the driver to READ IT BACK. A setter
     * that answered with another number, or a read-back that could not be
     * read, is a failed write - never a silent success, and never a value this
     * run will later save as its tuple.
     */
    const setVram = async (value: number, label: string): Promise<void> => {
      if (!api.applyVram) throw new Error(label + ' needs a VRAM write, which this host does not expose.');
      let reported: number;
      try {
        reported = await api.applyVram(value);
      } catch (error) {
        throw new Error(label + ' was refused: ' + (error instanceof Error ? error.message : String(error)));
      }
      const live = await api.readVram?.().catch(() => null) ?? null;
      if (!vramMatches(reported, value) || !vramMatches(live, value)) {
        throw new Error(label + ' did not read back (wrote ' + value + ' MHz, the driver reports '
          + (live === null ? 'nothing' : live + ' MHz') + ').');
      }
    };
    /** What the driver currently holds, or null when it cannot be read. */
    const readVramNow = async (): Promise<number | null> => {
      if (typeof api.readVram !== 'function') return null;
      return await api.readVram().catch(() => null) ?? null;
    };
    /**
     * Make the driver HOLD a value, verified. Already-there is confirmed by a
     * read (never assumed): a previous tuple may have left the clock somewhere
     * this run's own bookkeeping did not expect.
     */
    const ensureVram = async (value: number, label: string): Promise<void> => {
      if (!vramTracked) return;
      if (vramMatches(await readVramNow(), value)) return;
      await setVram(value, label);
    };
    /** Step back to the last PROVEN value and require the driver to confirm it. */
    const stepBackVram = (target: number): Promise<void> =>
      ensureVram(target, 'the VRAM step-back to ' + target + ' MHz');
    /** The accepted Undervolt candidate (the tuple the validation will pair). */
    const acceptedBest = best;
    /**
     * ONE VRAM step failed. The ladder reverts to the last PASSING value, proves
     * the driver holds it (an unverifiable step-back is fatal: the run must
     * never save a tuple the driver does not hold), and reports a plain outcome
     * instead of a raw abort string.
     */
    const failVramStep = async (
      index: number,
      step: number,
      priorGood: number,
      reason: string,
      state: 'failed' | 'unverified',
    ): Promise<boolean> => {
      let restored = true;
      try { await stepBackVram(priorGood); } catch { restored = false; }
      rowState(index, {
        state, vramMhz: step,
        detail: 'VRAM ' + step + ' MHz failed: ' + clause(reason)
          + (restored
            ? ' Stepped back to ' + priorGood + ' MHz; validating the combined ' + priorGood
              + ' MHz + UV −' + acceptedBest.targetMv + ' mV tuple.'
            : ' The step-back to ' + priorGood + ' MHz could not be verified.'),
      });
      return restored;
    };
    if (vramSteps.length > 0) {
      if (!vramTracked) {
        for (let offset = 0; offset < vramSteps.length; offset += 1) {
          rowState(vramRowStart + offset, {
            state: 'skipped', detail: 'VRAM writes cannot be verified in this host.',
          });
        }
      } else {
        for (let offset = 0; offset < vramSteps.length; offset += 1) {
          if (options.isCancelled()) { cancelled = true; break; }
          const index = vramRowStart + offset;
          const step = vramSteps[offset];
          const priorGood = lastGoodVram;
          rowState(index, { state: 'running', vramMhz: step, detail: 'Applying VRAM ' + step + ' MHz…' });
          try {
            await ensureVram(step, 'VRAM ' + step + ' MHz');
          } catch (error) {
            // The setter may have CHANGED the hardware even while it reported
            // a mismatch, so the previous PROVEN value is restored AND
            // verified; a step-back that cannot be verified must not continue
            // to a save.
            const restored = await failVramStep(index, step, priorGood,
              error instanceof Error ? error.message : String(error), 'failed');
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          await options.sleep(VF_UNDERVOLT_SETTLE_SEC * 1000);
          let window = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'VRAM ' + step, true);
          if (window.cancelled) { cancelled = true; break; }
          if (window.hard) {
            // A TDR / driver fault / Sysman reset is a host event: it still ends
            // the run (it must never be papered over by a session restart).
            rowState(index, { ...window, state: 'failed', vramMhz: step,
              detail: window.fatal ?? 'a hard hardware event ended the VRAM step.' });
            throw new Error(window.fatal ?? 'a hard hardware event ended the VRAM step.');
          }
          if (sessionEnded) {
            // The host ended the SESSION inside this step's window: THIS STEP
            // failed - not "not evidence" for the whole run. Step back, prove
            // the kept value, and continue on a FRESH session so the 60 s
            // combined validation can still run.
            const restored = await failVramStep(index, step, priorGood,
              sessionEndDetail ?? window.fatal ?? 'the Stability session ended.', 'failed');
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            await restartSession();
            break;
          }
          // The reach target is the ACCEPTED candidate's REQUESTED curve: a
          // VRAM row proves the same tuned V/F region the walk validated.
          let coverage = coverageVerdict({
            samples: window.samples, checks: window.artifactChecks,
            maxClockMhz: window.maxClockMhz, stress: window.stress,
            requestedRungMhz: reachRungOf(best.requested),
          });
          if (!window.fatal && !coverage.ok && canRetest()) {
            // The same one-retest rule the candidate rows use: a window with no
            // check / no load / no reach is retested once before it is rejected.
            retestsUsed += 1;
            const retestRow = status.rows.length;
            status.rows.push({
              id: 'vram-retest-' + retestRow, kind: 'validation', offset: null, vramMhz: step,
              label: 'Retest 60 s · coverage · VRAM ' + step + ' MHz', state: 'running', detail: '',
              meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
              voltageDeltaMv: null, tempC: null, vramTempC: null, samples: 0,
              artifactChecks: 0, unverified: false, curve: null,
            });
            emit();
            const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'VRAM coverage retest', true);
            const retestCoverage = coverageVerdict({
              samples: retest.samples, checks: retest.artifactChecks,
              maxClockMhz: retest.maxClockMhz, stress: retest.stress,
              requestedRungMhz: reachRungOf(best.requested),
            });
            const retestOk = !retest.fatal && !retest.cancelled && retestCoverage.ok;
            status.rows[retestRow] = {
              ...status.rows[retestRow], ...retest, vramMhz: step,
              state: retestOk ? 'passed' : retest.fatal ? 'failed' : 'unverified',
              unverified: !retestOk && !retest.fatal,
              detail: retest.fatal ? retest.fatal
                : retestCoverage.ok
                  ? 'The coverage retest proved VRAM ' + step + ' MHz ('
                    + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                  : 'The 60 s retest still lacks evidence: ' + retestCoverage.blocking,
            };
            emit();
            if (retest.cancelled) { cancelled = true; break; }
            if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the VRAM coverage retest.');
            if (sessionEnded) {
              const restored = await failVramStep(index, step, priorGood,
                sessionEndDetail ?? retest.fatal ?? 'the Stability session ended.', 'failed');
              status.rows[retestRow] = {
                ...status.rows[retestRow], ...retest, vramMhz: step, state: 'failed',
                detail: 'The retest ended with the session: '
                  + clause(sessionEndDetail ?? 'the Stability session ended.'),
              };
              emit();
              vramStopped = true;
              if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
              await restartSession();
              break;
            }
            if (retestOk) { window = retest; coverage = retestCoverage; }
          }
          if (window.fatal || !coverage.ok) {
            // A soft VRAM failure reverts EXACTLY ONE step (the prior PROVEN
            // value) and the combined validation still runs on that kept tuple.
            // A window without evidence is NOT a pass: it steps back the same
            // way, because the tuple was never proven either. The step-back
            // itself is verified - a swallowed revert failure would let the
            // save claim a tuple the driver never held.
            const restored = await failVramStep(index, step, priorGood,
              window.fatal ?? ('the window is not verified: ' + coverage.blocking),
              window.fatal ? 'failed' : 'unverified');
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          // Only a PROVEN step becomes the tuple's VRAM value.
          lastGoodVram = step;
          rowState(index, { ...window, state: 'passed', vramMhz: step,
            detail: 'VRAM ' + step + ' MHz held the ' + VF_UNDERVOLT_WINDOW_SEC + ' s window ('
              + evidenceCopy(window.artifactChecks, window.stress) + ').' });
        }
        for (let offset = 0; offset < vramSteps.length; offset += 1) {
          const index = vramRowStart + offset;
          if (status.rows[index]?.state === 'pending') {
            rowState(index, { state: 'skipped', detail: vramStopped ? 'Not tested after the VRAM step-back.' : 'No further VRAM step.' });
          }
        }
      }
    }
    if (cancelled) throw new Error('cancelled');
    if (fatal) throw new Error(fatal);

    // One 60 s validation per DISTINCT tuple. A failure steps down to a new
    // tuple; the new tuple gets its own single 60 s row. An unchanged tuple is
    // never confirmed twice.
    const baseVram = lastGoodVram;
    const tuples: Array<{ curve: VfCurvePoint[]; vram: number; best: Best }> = [];
    const addTuple = (curve: VfCurvePoint[], vram: number, source: Best): void => {
      const value = Math.max(vramStock, vram);
      if (tuples.some((tuple) => tuple.vram === value && vfRestoreMatches(tuple.curve, curve))) return;
      tuples.push({ curve, vram: value, best: source });
    };
    addTuple(best.curve, baseVram, best);
    if (baseVram > vramStock + 0.5) addTuple(best.curve, baseVram - vramStep, best);
    const prior = passing.length > 1 ? passing[passing.length - 2] : null;
    if (prior) {
      addTuple(prior.curve, baseVram, prior);
      if (baseVram > vramStock + 0.5) addTuple(prior.curve, baseVram - vramStep, prior);
    }
    const tupleList = tuples.slice(0, 3);
    let validationIndex = vramRowStart + vramSteps.length;
    let validated: { curve: VfCurvePoint[]; vram: number; best: Best } | null = null;
    let lastFailure = '';
    for (let attempt = 0; attempt < tupleList.length; attempt += 1) {
      const tuple = tupleList[attempt];
      if (attempt > 0) {
        status.rows.push({
          id: 'validation-' + (attempt + 1), kind: 'validation', offset: null, vramMhz: tuple.vram,
          label: 'Validation 60 s', state: 'pending', detail: '', meanClockMhz: null,
          maxClockMhz: null, spreadMhz: null, measuredVoltageV: null, voltageDeltaMv: null,
          tempC: null, vramTempC: null, samples: 0, artifactChecks: 0, unverified: false, curve: null,
        });
        validationIndex = status.rows.length - 1;
      }
      rowState(validationIndex, {
        state: 'running', vramMhz: tuple.vram, curve: tuple.curve,
        voltageDeltaMv: tuple.best.deltaMv,
        detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM…',
      });
      const live = await api.readCurve().catch(() => null);
      // The validation tuple may already be live after the UV walk/VRAM
      // step-back. Re-writing it would be a voltage-only/normalized write;
      // skip the curve write and validate the tuple as-is.
      const applied = live && vfRestoreMatches(live, tuple.curve)
        ? {
          curve: live, ignored: false, activationVerdict: null, topDeltaMhz: null,
          maxFrequencyDeltaMhz: null, driverAdjusted: false, message: null,
        }
        : await applyCurve(tuple.curve, live ?? capture.live, 'validation');
      if (!applied || fatal) {
        rowState(validationIndex, { state: 'failed', detail: fatal ?? 'the curve was not applied.' });
        throw new Error(fatal ?? 'curve apply failed');
      }
      if (applied.ignored && !vfRestoreMatches(applied.curve, tuple.curve)) {
        // A no-op that left another curve live cannot validate THIS tuple.
        rowState(validationIndex, {
          state: 'failed',
          detail: 'No change / ignored edit: the driver did not apply the validation curve ('
            + (applied.message ?? 'the LIVE curve was unchanged') + ').',
        });
        throw new Error('the driver ignored the validation curve.');
      }
      const effective = applied.curve;
      // Verify what the driver ACTUALLY holds, not what this run last booked:
      // a failed earlier tuple may have left the clock elsewhere.
      try { await ensureVram(tuple.vram, 'the validation VRAM write'); } catch (error) {
        rowState(validationIndex, { state: 'failed', detail: error instanceof Error ? error.message : String(error) });
        throw new Error(error instanceof Error ? error.message : 'the validation VRAM write failed.');
      }
      let window = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'validation', true);
      if (window.hard) throw new Error(window.fatal ?? 'a hard hardware event ended the validation.');
      if (sessionEnded) {
        // The host ended the SESSION inside this validation window: this TUPLE
        // is not verified. Name it, start a FRESH session and step down to the
        // next tuple - never a raw abort, never a saved tuple.
        rowState(validationIndex, { ...window, state: 'failed',
          detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
            + clause(sessionEndDetail ?? window.fatal ?? 'the Stability session ended.')
            + ' Stepping down to the next tuple.' });
        lastFailure = sessionEndDetail ?? window.fatal ?? 'the Stability session ended during validation';
        await restartSession();
        continue;
      }
      let holds = window.meanClockMhz !== null && window.meanClockMhz >= obs0 - band;
      // Reach compares the REQUESTED payload of the tuple's candidate; the
      // read-back curve stays separate (it proves what the driver holds).
      let coverage = coverageVerdict({
        samples: window.samples, checks: window.artifactChecks,
        maxClockMhz: window.maxClockMhz, stress: window.stress,
        requestedRungMhz: reachRungOf(tuple.best.requested),
      });
      if (!window.fatal && !window.cancelled && holds && !coverage.ok && canRetest()) {
        // The same one-retest rule on the FINAL validation: a 60 s window that
        // recorded no check (or never reached the lifted top) is retested once
        // on the same tuple before the tuple is rejected.
        retestsUsed += 1;
        rowState(validationIndex, {
          state: 'running', vramMhz: tuple.vram, curve: tuple.curve,
          detail: 'Validation 60 s: coverage retest on the same tuple…',
        });
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'validation coverage retest', true);
        if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the validation retest.');
        if (sessionEnded) {
          rowState(validationIndex, { ...retest, state: 'failed',
            detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
              + clause(sessionEndDetail ?? retest.fatal ?? 'the Stability session ended.')
              + ' Stepping down to the next tuple.' });
          lastFailure = sessionEndDetail ?? retest.fatal ?? 'the Stability session ended during the validation retest';
          await restartSession();
          continue;
        }
        const retestHolds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const retestCoverage = coverageVerdict({
          samples: retest.samples, checks: retest.artifactChecks,
          maxClockMhz: retest.maxClockMhz, stress: retest.stress,
          requestedRungMhz: reachRungOf(tuple.best.requested),
        });
        if (!retest.cancelled && (retest.fatal || (retestHolds && retestCoverage.ok))) {
          window = retest;
          holds = retestHolds;
          coverage = retestCoverage;
        }
      }
      const ok = !window.fatal && !window.cancelled && holds && coverage.ok;
      rowState(validationIndex, {
        ...window, state: ok ? 'passed' : window.fatal || !holds ? 'failed' : 'unverified',
        unverified: !ok && !window.fatal && holds,
        curve: effective, vramMhz: tuple.vram,
        voltageDeltaMv: tuple.best.deltaMv,
        measuredVoltageV: tuple.best.measured ? window.measuredVoltageV : null,
        detail: window.fatal ? window.fatal
          : !holds ? 'Lost the stock clock during validation.'
            : !coverage.ok ? 'Validation is not verified: ' + coverage.blocking
              : 'Validation held the clock (' + evidenceCopy(window.artifactChecks, window.stress) + ').'
                + laneNote(),
      });
      if (window.cancelled) { cancelled = true; throw new Error('cancelled'); }
      if (window.hard) throw new Error(window.fatal ?? 'a hard hardware event ended the validation.');
      if (ok) {
        lastGoodVram = tuple.vram;
        validated = { curve: effective, vram: tuple.vram, best: tuple.best };
        break;
      }
      lastFailure = window.fatal
        ?? (!coverage.ok ? coverage.blocking ?? 'the validation was not verified'
          : 'the tuple did not hold the stock clock');
    }
    if (!validated) throw new Error('No tuning tuple held 60 s' + (lastFailure ? ': ' + lastFailure : '.'));

    const live = await api.readCurve().catch(() => null);
    if (!live || !vfRestoreMatches(live, validated.curve)) {
      throw new Error('the validated curve did not read back before save.');
    }
    // The combined tuple includes the VRAM clock: the driver must still HOLD
    // the value this run validated. A curve read-back alone never proves it,
    // and a VF-only host (or an unreadable VRAM surface) is never asked for a
    // fabricated 0 MHz read-back.
    if (vramTracked) {
      const liveVram = await api.readVram?.().catch(() => null) ?? null;
      if (!vramMatches(liveVram, validated.vram)) {
        throw new Error('the validated VRAM clock did not read back before save (expected '
          + validated.vram + ' MHz, the driver reports '
          + (liveVram === null ? 'nothing' : liveVram + ' MHz') + ').');
      }
    }
    const save = await api.saveProfile({
      curve: validated.curve,
      powerLimitW: capture.powerLimitW,
      // An untracked VRAM surface saves nothing rather than a synthetic value.
      vramMhz: vramTracked ? validated.vram : capture.vramMhz ?? null,
    });
    status.profileSaved = save.saved;
    status.profileActivated = save.activated;
    status.activationStatus = save.status;
    status.activationMessage = save.message ?? null;
    if (!save.saved || !save.activated) throw new Error(save.message ?? 'the Undervolt profile was not activated.');
    try { await api.clearJournal(); status.journalCleared = true; } catch { status.journalCleared = false; }
    applied = true;
    status.winner = validated.curve;
    status.winnerMeanMhz = validated.best.mean;
    status.voltageDeltaMv = validated.best.deltaMv;
    status.voltageMeasured = validated.best.measured;
    // A stock fallback has no voltage reduction to claim: name the stock
    // clock and the VRAM calibrated with it, never "@ +0 mV".
    status.claim = tuningFinishedUndervolt(
      validated.vram, validated.best.deltaMv === 0 ? null : validated.best.deltaMv,
    );
    status.message = status.claim;
    status.phase = 'completed';
    status.rows = status.rows.filter((row) => row.state !== 'pending');
    emit();
  } catch (error) {
    if (!fatal) fatal = error instanceof Error ? error.message : String(error);
    if (fatal === 'cancelled' || options.isCancelled()) cancelled = true;
    status.fatal = cancelled ? null : fatal;
    status.phase = cancelled ? 'cancelled' : 'failed';
    status.message = cancelled ? 'Cancelled; restoring the pre-sweep settings…' : fatal;
  } finally {
    if (sessionId) { try { await api.cancelSession(sessionId); } catch { /* already final */ } }
    if (!applied) {
      status.phase = 'restoring';
      status.message = 'Restoring the pre-sweep settings…';
      emit();
      try { await api.journal({ phase: 'restoring', stage: null, label: 'restore', requested: null, verified: null }); } catch { /* best effort */ }
      const captured = capture as VfUndervoltCapture | null;
      if (captured) {
        let curveOk = false;
        let restoreError: string | null = null;
        try {
          await api.restoreCurve(captured.stock);
          const live = await api.readCurve().catch(() => null);
          if (live === null) {
            // Unreadable is UNAVAILABLE, not "restored": the journal stays, and
            // nothing here substitutes a synthetic STOCK curve to clear it.
            restoreError = 'the live VF curve is unavailable, so the restore is unverified';
          } else {
            curveOk = vfRestoreMatches(live, captured.stock);
          }
        } catch (error) {
          restoreError = error instanceof Error ? error.message : String(error);
        }
        let scalarsOk = false;
        try {
          await api.restoreBaseline(captured.baseline);
          scalarsOk = await api.verifyBaseline(captured.baseline);
        } catch { scalarsOk = false; }
        status.restored = curveOk && scalarsOk;
        if (status.restored) {
          try { await api.clearJournal(); status.journalCleared = true; } catch { status.journalCleared = false; }
        }
        try { await api.restoreMode(); } catch { /* best effort */ }
        if (!curveOk) {
          status.fatal = status.fatal ?? restoreError
            ?? 'the VF curve did not read back as the captured stock curve.';
        }
        if (!status.restored) status.fatal = status.fatal ?? 'the pre-sweep tuple could not be verified as restored.';
      }
    }
    if (!applied) {
      status.phase = status.restored
        ? (cancelled ? 'cancelled' : 'failed')
        : 'failed';
      if (cancelled) status.message = 'Cancelled; the pre-sweep settings were restored.';
      else if (!status.message || status.message === 'Restoring the pre-sweep settings…') {
        status.message = status.fatal ?? 'Undervolt stopped; the pre-sweep settings were restored.';
      }
    }
    emit();
  }
  return {
    ...status,
    rows: status.rows.filter((row) => row.kind !== 'candidate' || (row.state !== 'pending' && row.state !== 'skipped'))
      .map((row) => ({ ...row, curve: row.curve ? cloneCurve(row.curve) : null })),
    winner: status.winner ? cloneCurve(status.winner) : null,
  };
}
