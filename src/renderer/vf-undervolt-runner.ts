// Arc Power - curve-only VF Undervolt runner (DOM-free).
//
// Walks k*, k*−1, ... downward, applies each curve, settles 3 s, runs a 24 s
// evidence window, and keeps the lowest-voltage candidate that holds the stock
// clock inside the baseline noise band and loaded
// the GPU. The VRAM stage runs 12 s screen windows (probe shortfall advisory).
// Then one 60 s validation and a saved/activated curve-only profile.
// No scalar voltage offset exists in this flow; the voltage effect is measured
// (gpuVoltageV) or derived from the stock curve mapping.

import { isValidNativeVfCurve, type VfCurvePoint } from './pure/vf-curve.ts';
import type { StabilityLoadProfile, VfCurveRange } from './types.ts';
import { VF_SEARCH_ADOPTION_MHZ, vfCurveLiftCopy, vfCurveShapeMatches, vfCurveWithinAdoption, vfIsVoltageOnlyWrite, vfRestoreMatches } from './pure/vf-scan.ts';
import {
  VF_UNDERVOLT_MAX_CANDIDATES, VF_UNDERVOLT_SETTLE_SEC, VF_UNDERVOLT_WINDOW_SEC,
  VF_UNDERVOLT_VRAM_WINDOW_SEC,
  VF_UNDERVOLT_TERMINAL_GRACE_MS, VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_TARGET_MV,
  VF_UNDERVOLT_MAX_RETESTS, VF_UNDERVOLT_PROBE_INTERVAL, VF_UNDERVOLT_REACH_TOLERANCE_MHZ,
  buildVfUndervoltPlan, vfUndervoltCandidatesFor, vfUndervoltReachMhz, vfUndervoltReachTargetMhz,
  vfUndervoltSessionSeconds, vfUndervoltNoise, vfUndervoltCoverageEvidence, vramProbeCoverage,
  VF_UNDERVOLT_CURVE_MIN_LEVELS, VF_UNDERVOLT_CURVE_SPREAD_MIN_MHZ,
  VRAM_PROBE_BANDS_PER_CHECK_FALLBACK, VRAM_PROBE_CYCLE_SUBMISSIONS_FALLBACK,
  type VfCurveCoverage, type VfCurveSample,
} from './pure/vf-undervolt.ts';
import {
  AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC, CURVE_SWEEP_STRESS_FRACTION, AUTO_OC_VRAM_STEP_MHZ, AUTO_OC_VRAM_TARGET_MHZ,
  autoOcStressEvidence, classifyVramFailure, isAutoOcRetryableWindowAbortReason, planVramStage, wheaCoverageWarning, normalizeWheaRecords,
  type AutoOcRenderFault, type AutoOcStageInput, type AutoOcStressEvidence,
} from './pure/auto-oc.ts';
import {
  vfDerivedVoltageDeltaMv, vfStockVoltageAtMv, vfUndervoltAnchor,
} from './pure/vf-voltage.ts';
import { tuningFinishedUndervolt } from './pure/auto-tuning-copy.ts';
import type { AutoOcBaseline } from './auto-oc-runner.ts';
import { buildWindowInput, classifyWindow, type WindowCause, type WindowInputContext, type RowCause } from './pure/window-verdict.ts';
import type { HostTerminalEvidence } from './pure/validation-terminal.ts';
import { awaitTdrRecovery, tdrSalvageCapNote, type TdrRecoveryProbe } from './pure/tdr-salvage.ts';
import { recordVfCleanupFromEnvelope, type VfDiagnostic } from './pure/vf-apply-outcome.ts';

export interface VfUndervoltWindow {
  loadProfile?: string | null;
  curveCoverage?: VfCurveCoverage | null;
  curveSamples?: VfCurveSample[] | null;
  workloadPlanIntensity?: number | null;
  throttle?: Record<string, unknown> | number | null;
  state?: 'running' | 'completed' | 'aborted' | string | null;
  outcome?: string | null;
  abortReason?: string | null;
  sampleCount?: number | null;
  artifactChecks?: number | null;
  tdrCount?: number | null;
  artifactErrorCount?: number | null;
  vramAllocationComplete?: boolean | null;
  wheaErrorCount?: number | null;
  wheaRecords?: number | readonly unknown[];
  wheaAvailable?: boolean | null;
  wheaChecked?: boolean | null;
  wheaStage?: string | null;
  wheaReasonCode?: string | null;
  wheaError?: string | null;
  wheaCoverage?: import('./types.ts').WheaCoverage | null;
  wheaWarning?: import('./types.ts').WheaWarning | null;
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
  /** Probe residency plan for this allocation (native, additive). */
  workloadProbeBandsPerCheck?: number | null;
  /** Submissions in one full (target, band) probe cycle (native, additive). */
  workloadProbeCycleSubmissions?: number | null;
  /** `exact-alu` when the allocation built the integer compute oracle. */
  workloadProbeComputeOracle?: string | null;
  /** Attribution of the FIRST render-integrity failure (native, additive):
   *  which half failed (lagged band probe / exact-ALU oracle), and for a band
   *  failure the target, band start and tick it came from. */
  workloadArtifactFailure?: VfArtifactFailure | null;
  /** WebView2 process-failure evidence recorded while this run was active. */
  renderFaults?: AutoOcRenderFault[] | null;
  abortDetails?: { source?: string | null; kind?: string | null; at?: number | null; runId?: string | null; renderFaults?: AutoOcRenderFault[] | null } | null;
}

/** Native attribution of one render-integrity failure. Counters are bytes. */
export interface VfArtifactFailure {
  bandProbeFailed?: boolean | null;
  aluOracleFailed?: boolean | null;
  bandProbeMismatchedBytes?: number | null;
  aluOracleMismatchedBytes?: number | null;
  target?: number | null;
  bandStart?: number | null;
  bandTick?: number | null;
  tick?: number | null;
  seed?: number | null;
}

/** Per-row provenance of the probe evidence behind a VRAM/validation verdict. */
export interface VfProbeEvidence {
  checks: number;
  /** One full (target, band) cycle was read in this window. */
  covered: boolean;
  /** What was short of a full cycle, or null when covered. */
  coverageReason: string | null;
  /** Completed checks per second over the window's real elapsed time. */
  checkRate: number;
  submits: number | null;
  requiredChecks: number;
  requiredSubmits: number;
  submissionsKnown: boolean;
  bandsPerCheck: number;
  cycleSubmissions: number;
  computeOracle: string;
  /** First native artifact failure in the window, when one was recorded. */
  artifactFailure: VfArtifactFailure | null;
}

/** Window-local, copy-only evidence. It never participates in a verdict. */
export interface VfClockHoldEvidence {
  window: 'baseline' | 'candidate' | 'validation';
  label: string;
  runId: string | null;
  meanClockMhz: number | null;
  baselineMeanMhz: number | null;
  noiseBandMhz: number | null;
  clockHolds: boolean | null;
  state: string | null;
  outcome: string | null;
  abortReason: string | null;
  clockLevels: number;
  sliceIssue: string | null;
  probe: { covered: boolean; reason: string | null; checks: number; requiredChecks: number; submits: number | null; requiredSubmits: number; submissionsKnown: boolean };
}

/** Bounded host codes/IDs only: do not copy arbitrary host error text. */
function clockEvidenceCode(value: unknown): string | null {
  return typeof value === 'string' && /^[a-zA-Z0-9_-]{1,80}$/.test(value) ? value : null;
}

/** Snapshot is passed to the existing Copy diagnostics action, never persisted. */
export function formatVfUndervoltClockDiagnostics(status: Pick<VfUndervoltStatus, 'clockHoldEvidence'>): string {
  const entries = status.clockHoldEvidence ?? [];
  return entries.length ? 'Undervolt clock-hold windows:\n' + entries.map((entry) => JSON.stringify(entry)).join('\n') : '';
}

export function buildVfWindowInput(before: VfUndervoltWindow | null | undefined, after: VfUndervoltWindow | null | undefined, context: WindowInputContext) {
  const counters = (sample: VfUndervoltWindow | null | undefined) => ({
    samples: sample?.sampleCount, checks: sample?.artifactChecks, artifactErrors: sample?.artifactErrorCount,
    tdr: sample?.tdrCount, whea: sample?.wheaErrorCount, thresholds: sample?.thresholdBreaches,
  });
  return buildWindowInput(counters(before), counters(after), context);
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
  /** The user excluded the VRAM stage: no VRAM writes, no tuned VRAM claim. */
  vramExcluded?: boolean;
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
  /** The native VF diagnostic for this write (carried through verbatim). */
  vfDiagnostic?: VfDiagnostic | null;
  /** Authoritative post-op native cleanup-latch state for this device. */
  cleanupPending?: boolean | null;
  /** The physical device this envelope belongs to (the latch-store key). */
  deviceKey?: string | null;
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
  startSession(seconds: number, options?: { probeInterval?: number; loadProfile?: StabilityLoadProfile; validation?: boolean }): Promise<string>;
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
  /** Read-only post-TDR recovery probe (device present, recovery worker idle,
   *  TDR policy known). Optional: a host that cannot verify recovery keeps the
   *  pre-salvage fatal behavior. */
  tdrRecovery?(): Promise<TdrRecoveryProbe | null>;
  now(): number;
}

export interface VfUndervoltRowResult {
  /** Host-reported record count; absent when the host did not report it. */
  wheaRecords?: number;
  id: string;
  kind: 'baseline' | 'candidate' | 'vram' | 'validation';
  offset: number | null;
  /** Display MHz for a VRAM step row; null otherwise. */
  vramMhz: number | null;
  /** Last clock reported by a status poll in this window; presentation only. */
  observedVramMhz: number | null;
  vramDeltaMhz: number | null;
  label: string;
  /** `unverified` is a window that ran but whose probe/load evidence is
   *  missing: it is never a pass and never a hardware failure. */
  state: 'pending' | 'running' | 'passed' | 'failed' | 'unverified' | 'skipped';
  detail: string;
  causes?: RowCause[];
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
  /** True when the row is NOT proven: missing probe check, load or terminal
   *  evidence. Reported honestly instead of a pass. */
  unverified: boolean;
  throttled?: boolean;
  clockLevels?: number | null;
  clockRangeMhz?: number | null;
  loadProfile?: string | null;
  /** Additive, presentation-only: exact host terminal state/outcome observed
   *  for a validation row's window. Never read by any decision, gate,
   *  comparison, restore, or journal logic. */
  hostTerminal?: HostTerminalEvidence | null;
  windowEvidence?: { sweep: string; reach: string };
  /** Probe provenance for a VRAM/validation row: checks, effective rate and
   *  band/oracle attribution. Presentation and audit only; the verdict is
   *  already encoded in `state`. */
  probeEvidence?: VfProbeEvidence | null;
  /** WebView2 process-failure evidence attributed to this row. */
  renderFault?: AutoOcRenderFault | null;
  curve: VfCurvePoint[] | null;
}

export interface VfUndervoltStatus {
  /** Bounded snapshots of clock-hold windows, for diagnostics only. */
  clockHoldEvidence?: VfClockHoldEvidence[];
  wheaWarningText?: string | null;
  wheaWarning?: import('./types.ts').WheaWarning | null;
  phase: 'idle' | 'running' | 'restoring' | 'completed' | 'failed' | 'cancelled';
  rows: VfUndervoltRowResult[];
  activeIndex: number;
  baselineMeanMhz: number | null;
  /** Deprecated alias of meanNoiseMhz. */
  noiseMhz: number | null;
  meanNoiseMhz: number | null;
  clockRangeMhz: number | null;
  anchorIndex: number | null;
  winner: VfCurvePoint[] | null;
  winnerMeanMhz: number | null;
  /** A DEFERRED run validated a tuned tuple that is live but not saved: the
   *  result panel may apply or discard it. Always false on the immediate
   *  path, and false on every failure/cancellation. */
  resultReady: boolean;
  /** The VRAM clock the result describes (null when VRAM was excluded or
   *  untracked and unknown). */
  winnerVramMhz: number | null;
  /** The result includes the VRAM stage (the user did not exclude it). */
  vramIncluded: boolean;
  /** This host can write AND read back the VRAM clock, so the result's VRAM
   *  value is a verified tuple member. */
  vramTracked: boolean;
  /** VRAM step size in display MHz (null before the stage is planned). */
  vramStepMhz: number | null;
  /** The pre-run VRAM floor (stock) in display MHz. */
  vramFloorMhz: number | null;
  /** The last accepted rung BELOW the winner's curve (the stock curve when the
   *  winner was the first rung). Never derived arithmetically from the winner. */
  stepBackCurve: VfCurvePoint[] | null;
  /** The mV target the winning walk rung aimed for (0 for stock). */
  winnerTargetMv: number | null;
  voltageDeltaMv: number | null;
  voltageMeasured: boolean;
  /** True when the walk was stopped by the Auto Tuning voltage target or the hard cap. */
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
  /** True when the run stopped on the VF cleanup latch (never a driver
   *  refusal), or when the recovery journal could not be cleared after a
   *  successful apply: the next boot may read it as an interrupted run and
   *  restore the pre-sweep tuple. */
  cleanupPending?: boolean;
  /** The first cleanup-pending diagnostic, when the run stopped on the latch. */
  vfDiagnostic?: VfDiagnostic | null;
  /** Planned row count (baseline + candidates + VRAM + validation) for step copy. */
  totalSteps?: number;
  fatal: string | null;
  claim: string;
  message: string;
}

export interface VfUndervoltOptions {
  isCancelled(): boolean;
  onStatus(status: VfUndervoltStatus): void;
  sleep(ms: number): Promise<void>;
  pollMs?: number;
  /** Maximum wait for a VRAM setter or read-back. */
  vramTimeoutMs?: number;
  abortTemperatureC?: number;
  /** End the run with the validated tuple LIVE but not saved or activated,
   *  and expose it through a `resultReady` status for the result panel.
   *  Default false keeps the immediate save/activate behaviour unchanged. */
  deferApply?: boolean;
}

const SYS_LANE_ADVISORY = 'Device-health lane unavailable (advisory).';
const TDR_RECOVERY_COPY_LAST_STABLE = 'TDR occurred; restored last stable curve and retested.';
const TDR_RECOVERY_COPY_STOCK = 'TDR occurred; restored stock curve and retested.';
const BASELINE_TDR_FATAL = 'TDR on stock settings - stock is not stable; aborting.';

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
  const pollMs = Math.min(1000, Math.max(1, options.pollMs ?? 1000));
  const abortC = options.abortTemperatureC ?? 85;
  // Opt-in DEFERRED apply: the validated tuple stays live and unsaved, and the
  // result is exposed for the fly-in. Absent/false keeps today's behaviour.
  const deferred = options.deferApply === true;
  const rows: VfUndervoltRowResult[] = [];
  const noWheaRows = new Set<string>();
  const status: VfUndervoltStatus = {
    phase: 'running', rows, activeIndex: -1, baselineMeanMhz: null, noiseMhz: null, meanNoiseMhz: null, clockRangeMhz: null, anchorIndex: null,
    winner: null, winnerMeanMhz: null, resultReady: false, winnerVramMhz: null,
    vramIncluded: false, vramTracked: false, vramStepMhz: null, vramFloorMhz: null,
    stepBackCurve: null, winnerTargetMv: null,
    voltageDeltaMv: null, voltageMeasured: false,
    boundReached: false, limitFound: false, winnerNote: null,
    profileSaved: false, profileActivated: false, activationStatus: null, activationMessage: null,
    journalCleared: false, restored: false, fatal: null, claim: '', message: 'Starting the VF Undervolt...',
  };
  const makeRows = (plan: ReturnType<typeof buildVfUndervoltPlan>): VfUndervoltRowResult[] => plan.map((row) => ({
    id: row.id, kind: row.kind, offset: row.offset, vramMhz: row.vramMhz, label: row.label,
    state: 'pending', detail: '', meanClockMhz: null, maxClockMhz: null, spreadMhz: null,
    measuredVoltageV: null, voltageDeltaMv: row.voltageDeltaMv ?? null, tempC: null, vramTempC: null,
    observedVramMhz: null, vramDeltaMhz: null, samples: 0, artifactChecks: 0, unverified: false, curve: null,
  }));
  const emit = (): void => {
    for (const row of status.rows) {
      if (noWheaRows.has(row.id) && !row.detail.includes('no WHEA coverage')) row.detail += ' · no WHEA coverage';
      if ((row.state === 'failed' || row.state === 'unverified') && !row.causes?.length) row.causes = [{ kind: 'other' }];
      row.vramDeltaMhz = row.observedVramMhz !== null && row.vramMhz !== null
        ? row.observedVramMhz - row.vramMhz : null;
      if (row.state !== 'running' && row.state !== 'pending' && row.loadProfile === 'curve-sweep' && !row.detail.includes('· sweep ')) {
        row.detail += ' · sweep ' + Math.round(row.clockRangeMhz ?? row.spreadMhz ?? 0) + ' MHz / ' + (row.clockLevels ?? 0) + ' levels';
      }
      if (row.windowEvidence && !row.detail.includes(' · sweep evidence:')
        && !row.detail.startsWith(TDR_RECOVERY_COPY_LAST_STABLE) && !row.detail.startsWith(TDR_RECOVERY_COPY_STOCK)
        && !row.detail.startsWith(BASELINE_TDR_FATAL)) {
        row.detail += ' · sweep evidence: ' + row.windowEvidence.sweep
          + (row.windowEvidence.reach ? ' · ' + row.windowEvidence.reach : '');
      }
    }
    options.onStatus({
    ...status,
    clockHoldEvidence: status.clockHoldEvidence?.map((entry) => ({ ...entry, probe: { ...entry.probe } })),
    rows: status.rows.map((row) => ({ ...row, curve: row.curve ? cloneCurve(row.curve) : null })),
    winner: status.winner ? cloneCurve(status.winner) : null,
    });
  };
  const num = (value: unknown): number | null => {
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : null;
  };
  const rowState = (index: number, patch: Partial<VfUndervoltRowResult>): void => {
    if (index < 0 || index >= status.rows.length) return;
    status.rows[index] = { ...status.rows[index], ...patch,
      ...((patch.state === 'failed' || patch.state === 'unverified') && !patch.causes ? { causes: [{ kind: 'other' }] } : {}) };
    if (patch.state === 'passed') status.rows[index].causes = [];
    status.activeIndex = index;
    emit();
  };
  let capture: VfUndervoltCapture | null = null;
  let sessionId: string | null = null;
  let fatal: string | null = null;
  let cancelled = false;
  let applied = false;
  // The validated tuple stays LIVE at the end of the run: the immediate
  // path's saved/activated profile, or a deferred validated result. The
  // finally restore runs only when nothing was kept. Never exposed.
  let keptLive = false;
  let vramOperationUncertain = false;
  const boundedVram = async <T>(operation: Promise<T>, label: string): Promise<T> => {
    const requested = options.vramTimeoutMs ?? 15000;
    const timeoutMs = Number.isFinite(requested) && requested > 0 ? Math.min(requested, 30000) : 15000;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([operation, new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => {
          vramOperationUncertain = true;
          status.cleanupPending = true;
          reject(new Error(label + ' timed out. The device state is uncertain.'));
        }, timeoutMs);
      })]);
    } finally { if (timer !== undefined) clearTimeout(timer); }
  };
  let lastWindow: VfUndervoltWindow | null = null;
  let currentEvidence = { sweep: '', reach: '' };
  let windowTerminalGate: { ok: boolean; blocking: string | null } = { ok: true, blocking: null };
  /**
   * The SESSION ended before a window's own duration. This is fatal to the
   * SESSION, not a failed tuple: every later window would poll a dead run, and
   * a fallback tuple validated against it would be fabricated evidence.
   */
  let sessionEnded = false;
  let sessionEndDetail: string | null = null;
  /**
   * ONE consecutive-failure counter for the current recovery chain, shared
   * by TDR and soft artifact/health failures (mixed chains advance the
   * same ladder; see planEscalationLadder in pure/auto-oc.ts). Reset to
   * zero by every passing 60 s retest. The runWindow hard gate treats a
   * TDR as hard only once the counter reaches the ladder depth (3), so
   * recoverable TDRs step back instead of aborting the run.
   */
  let consecutiveFailures = 0;
  /**
   * The clock the card ACTUALLY reached at stock (the highest peak any baseline
   * window observed). It is the achievable boost ceiling this run can hold, and
   * therefore the reach reference for every tuned row. Null when the baseline
   * produced no usable peak - then the reach reference is unavailable.
   */
  let baselinePeakMhz: number | null = null;
  let laneAdvisory: string | null = null;
  const laneNote = (): string => laneAdvisory ? ' · ' + laneAdvisory : '';
  const noteLane = (sample: VfUndervoltWindow | null): void => {
    if (!sample) return;
    const activeRow = status.rows[status.activeIndex];
    const records = normalizeWheaRecords(sample.wheaRecords);
    if (activeRow && records !== undefined) activeRow.wheaRecords = records;
    const warning = wheaCoverageWarning({ available: sample.wheaAvailable, checked: sample.wheaChecked,
      stage: sample.wheaStage, reasonCode: sample.wheaReasonCode, error: sample.wheaError, coverage: sample.wheaCoverage }, sample.wheaWarning);
    if (warning) {
      if (!status.wheaWarningText || (status.wheaWarningText.includes('(unchecked)') && !warning.includes('(unchecked)'))) status.wheaWarningText = warning;
      if (activeRow) noWheaRows.add(activeRow.id);
    }
    if (sample.wheaWarning) status.wheaWarning ??= sample.wheaWarning;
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
  /** The last polled window, read through a closure so flow narrowing in the
   *  main try block never sees the initial null. */
  const lastWindowSample = (): VfUndervoltWindow | null => lastWindow;
  /** Additive, presentation-only: copy the host's exact terminal fields. */
  const hostTerminalOf = (sample: VfUndervoltWindow | null | undefined): HostTerminalEvidence | null =>
    sample ? { state: sample.state ?? null, outcome: sample.outcome ?? null } : null;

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

  const diagnose = (input: { clocks: number[]; samples: number; checks: number; vramEvidence: boolean; tdrEvidence?: boolean }): { detail: string; causes: RowCause[] } | null => {
    const last = lastWindow;
    const failure = (detail: string, causes: RowCause[] = [{ kind: 'other' }]) => ({ detail, causes });
    if (!last) return failure('the Stability session returned no sample.');
    const reason = String(last.abortReason ?? '');
    // Preserve all named, attributable hardware events without using prose.
    const events: RowCause[] = [];
    if ((!input.vramEvidence && Number(last.artifactErrorCount ?? 0) > 0) || reason === 'artifact-error') events.push({ kind: 'artifact' });
    if (input.tdrEvidence === true) events.push({ kind: 'tdr' });
    if ((!input.vramEvidence && Number(last.wheaErrorCount ?? 0) > 0) || reason === 'whea') events.push({ kind: 'whea' });
    if (Number(last.driverFaultCount ?? 0) > 0 || reason === 'driver-fault') events.push({ kind: 'driver-fault' });
    if (Number(last.driverFaultCount ?? 0) > 0 || reason === 'driver-fault') {
      return failure('a Display driver fault occurred' + (reason === 'driver-fault' ? ' (driver-fault)' : '') + '.', events);
    }
    if (input.tdrEvidence === true) {
      return failure('a TDR/device-removed event occurred' + (reason === 'tdr' ? ' (tdr)' : '') + '.', events);
    }
    if ((!input.vramEvidence && Number(last.artifactErrorCount ?? 0) > 0) || reason === 'artifact-error') {
      const count = Number(last.artifactErrorCount ?? 0);
      return failure('a render-integrity mismatch occurred (' + (reason === 'artifact-error' ? 'artifact-error' : 'probe')
        + (count > 0 ? ': ' + count + ' mismatch' + (count === 1 ? '' : 'es') : '') + ').', events);
    }
    if ((!input.vramEvidence && Number(last.wheaErrorCount ?? 0) > 0) || reason === 'whea') {
      return failure('new WHEA records appeared' + (reason === 'whea' ? ' (whea)' : '') + '.', events);
    }
    if (reason === 'sysman-reset-required') return failure('the Sysman device-health lane required a device reset (sysman-reset-required).');
    if (!input.vramEvidence && Number(last.thresholdBreaches ?? 0) > 0) return failure('a threshold was breached.', [{ kind: 'threshold' }]);
    const temp = num(last.tempC);
    if (temp !== null && temp > abortC) return failure('the GPU reached ' + temp + ' °C.');
    if (reason === 'gpu-temperature') return failure('the GPU reached the thermal abort limit'
      + (temp === null ? '' : ' (' + temp + ' °C)') + ' (gpu-temperature).');
    if (reason.startsWith('sysman-')) return failure('the Sysman device-health lane reported ' + reason + '.');
    if (reason !== 'curve-coverage-unverified' && (reason.length > 0 || (last.state ?? '') === 'aborted')) return failure(abortedCopy(last));
    if (reason === 'curve-coverage-unverified') return null;
    if (input.clocks.length === 0) return failure('no clock samples were collected.');
    if (input.samples <= 0) return failure('the window produced no sample.');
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
   * - REACH and sweep coverage are recorded as evidence only.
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
    /** Probe provenance for this window. */
    probe?: VfProbeEvidence | null;
    /** VRAM/validation rows require one full (target, band) probe cycle: a
     *  window with a handful of checks is not evidence about 7.6 GiB. */
    requireProbeCycle?: boolean;
    /** The probe-cycle shortfall is advisory for this row: it stays in
     *  `probeEvidence`, but it never blocks, is never surfaced as an error, and
     *  never demotes or steps a rung back. A short VRAM screen window sets it;
     *  the 60 s final validation keeps the strict cycle gate. */
    probeAdvisory?: boolean;
  }): { ok: boolean; blocking: string | null; causes: RowCause[] } => {
    const blocking: string[] = [];
    const causes: RowCause[] = [];
    if (!windowTerminalGate.ok && windowTerminalGate.blocking) {
      blocking.push(windowTerminalGate.blocking);
      causes.push({ kind: 'other', text: lastWindow?.state === 'completed' && typeof lastWindow.outcome === 'string' && lastWindow.outcome.trim()
        ? 'host validation completed without a passing result' : 'host validation not finished' });
    }
    if (input.samples > 0 && input.checks <= 0) {
      blocking.push('Coverage unverified: no artifact check.');
      causes.push({ kind: 'other', text: 'no artifact check' });
    }
    const probeEvidence = input.probe;
    if (input.requireProbeCycle && !probeEvidence?.covered && !input.probeAdvisory) {
      blocking.push('Coverage unverified: ' + (probeEvidence?.coverageReason
        ?? 'no probe evidence for one full (target, band) cycle.'));
      causes.push({ kind: 'other', text: 'low probe coverage' });
    }
    if (!input.stress.measured || input.stress.bytesPerSec === null) {
      causes.push({ kind: 'unmeasured-throughput' });
      blocking.push('Load unverified: no measured throughput.');
    } else if (input.stress.collapsed) {
      const floor = Math.round(AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC * (lastWindow?.loadProfile === 'curve-sweep' ? CURVE_SWEEP_STRESS_FRACTION : 1) / 1e9);
      causes.push({ kind: 'load-collapse', text: (input.stress.bytesPerSec / 1e9).toFixed(1) + ' GB/s below ' + floor + ' GB/s floor' });
      blocking.push('Load unverified: ' + input.stress.summary + ' - under the '
        + Math.round(AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC * (lastWindow?.loadProfile === 'curve-sweep' ? CURVE_SWEEP_STRESS_FRACTION : 1) / 1e9) + ' GB/s floor.');
    }
    if (input.requestedRungMhz !== undefined) {
      const reach = vfUndervoltReachTargetMhz(input.requestedRungMhz, baselinePeakMhz);
      currentEvidence.reach = 'Reach evidence: peak '
        + (input.maxClockMhz === null ? 'unavailable' : Math.round(input.maxClockMhz) + ' MHz')
        + ', achievable target ' + (reach === null ? 'unavailable' : Math.round(reach) + ' MHz')
        + (reach !== null && input.maxClockMhz !== null && input.maxClockMhz < reach - VF_UNDERVOLT_REACH_TOLERANCE_MHZ
          ? ' (below target by more than ' + VF_UNDERVOLT_REACH_TOLERANCE_MHZ + ' MHz)' : '');
    }
    return { ok: blocking.length === 0, blocking: blocking.length === 0 ? null : blocking.join(' '), causes };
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

  /** TDR evidence ONLY: abortReason 'tdr' or a positive tdrCount delta from the window boundary. */
  const tdrFailure = (sample: VfUndervoltWindow | null | undefined, boundarySample?: VfUndervoltWindow | null): boolean => {
    if (!sample) return false;
    if (String(sample.abortReason ?? '') === 'tdr') return true;
    const before = boundarySample?.tdrCount;
    if (before === null || before === undefined || !Number.isFinite(Number(before))) return false;
    return Number(sample.tdrCount ?? 0) > Number(before);
  };
  /** Other-hard predicates, unchanged semantics: driver-fault, WHEA, device-removed text, Sysman. */
  const otherHardFailure = (): boolean => {
    const last = lastWindow;
    if (!last) return false;
    if (Number(last.driverFaultCount ?? 0) > 0) return true;
    if (Number(last.wheaErrorCount ?? 0) > 0) return true;
    const reason = String(last.abortReason ?? '');
    return last.state === 'aborted'
      && (reason === 'driver-fault' || reason === 'whea'
        || reason === 'device-removed' || reason.startsWith('sysman-'));
  };
  const hardFailure = (boundarySample?: VfUndervoltWindow | null): boolean => {
    const last = lastWindow;
    if (!last) return false;
    return otherHardFailure() || tdrFailure(last, boundarySample);
  };

  /**
   * The REAL window outcome for VRAM classification, mapped from the VF
   * window's own evidence (shared cause, abort reason, hard flags) exactly
   * as the Core runner maps its window outcome - never a tautological
   * 'failed'. A generic infrastructure stop with no attributable evidence
   * maps to 'aborted' so classifyVramFailure returns fatal instead of
   * labelling it a VRAM instability step-back. The hard gate stays
   * authoritative: TDR/device-removed map to 'tdr' (fatal unless the single
   * recovery is still available, which callers check first).
   */
  const mappedVramOutcome = (w: Awaited<ReturnType<typeof runWindow>>, abortReason: string | null): string => {
    if (w.tdr || abortReason === 'tdr' || abortReason === 'device-removed') return 'tdr';
    if (abortReason === 'driver-fault'
      || [...w.causes, ...w.sharedCauses].some((cause) => cause.kind === 'driver-fault')) return 'driver-fault';
    switch (w.sharedCause) {
      case 'health': case 'artifact-abort': return 'health';
      case 'thermal': return 'thermal';
      case 'threshold': case 'load': case 'unmeasured-throughput': case 'no-proof': case 'thermal-missing': case 'allocation': return 'failed';
      default: break;
    }
    if (w.allocationFailed) return 'failed';
    return 'aborted';
  };
  const vramFailureActionFor = (
    w: Awaited<ReturnType<typeof runWindow>>,
    deltas?: { artifact: number; whea: number; tdr: number; threshold: number; driver: number },
  ): ReturnType<typeof classifyVramFailure> => {
    const abortReason = lastWindowSample()?.abortReason ?? null;
    const causeKinds = [...w.causes, ...w.sharedCauses].map((cause) => cause.kind);
    return classifyVramFailure({
      outcome: mappedVramOutcome(w, abortReason), abortReason,
      artifactDelta: deltas?.artifact ?? (causeKinds.includes('artifact') ? 1 : 0),
      wheaDelta: deltas?.whea ?? (causeKinds.includes('whea') ? 1 : 0),
      tdrDelta: deltas?.tdr ?? (w.tdr ? 1 : 0),
      thresholdDelta: deltas?.threshold ?? (causeKinds.includes('threshold') ? 1 : 0),
      driverFaultDelta: deltas?.driver ?? (causeKinds.includes('driver-fault') ? 1 : 0),
      samples: w.samples, checks: w.artifactChecks,
      allocationComplete: lastWindowSample()?.vramAllocationComplete ?? null,
      sessionEnded, causes: [...w.causes, ...w.sharedCauses],
    });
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
  let prepareWindow: (isFinalValidation: boolean) => Promise<void> = async () => {};
  let validationFinished = false;
  const runWindow = async (seconds: number, label: string, soft = false, isFinalValidation = false, vramEvidence = false, counterBoundary?: VfUndervoltWindow): Promise<{
    meanClockMhz: number | null; maxClockMhz: number | null; spreadMhz: number | null;
    measuredVoltageV: number | null; tempC: number | null; vramTempC: number | null; observedVramMhz: number | null;
    samples: number; artifactChecks: number; stress: AutoOcStressEvidence; elapsedMs: number;
    fatal: string | null; causes: RowCause[]; hard: boolean; tdr: boolean; otherHard: boolean; cancelled: boolean; throttled: boolean; clockLevels: number | null; clockRangeMhz: number | null; loadProfile: string | null; windowEvidence: { sweep: string; reach: string }; sharedCause: WindowCause; sharedCauses: RowCause[]; allocationFailed: boolean;
    /** Probe provenance: checks, effective rate, cycle coverage, and the
     *  native band/oracle attribution when a check failed. */
    probe: VfProbeEvidence;
    /** A WebView2 process failure observed inside this window (not before it). */
    renderFault: AutoOcRenderFault | null;
  }> => {
    await prepareWindow(isFinalValidation);
    // Sample the host only after preparation, the write and settling. A prior
    // window's last poll cannot account for samples produced in that gap.
    const boundary = await poll(sessionId ?? '');
    const boundaryRing = boundary?.curveSamples;
    let sequenceProblem: string | null = !Array.isArray(boundaryRing) || boundaryRing.length === 0
      || boundaryRing.some((entry) => !Number.isSafeInteger(entry?.s))
      ? 'window boundary samples unavailable' : null;
    const windowStartSeq = sequenceProblem ? 0 : Math.max(...boundaryRing!.map((entry) => entry.s));
    let highSeq = windowStartSeq;
    let previousRing = new Map<number, VfCurveSample>();
    let boundaryPrevious = -Infinity;
    for (const entry of Array.isArray(boundaryRing) ? boundaryRing : []) {
      if (!Number.isSafeInteger(entry?.s) || entry.s <= boundaryPrevious) {
        sequenceProblem = 'inconsistent sample sequence at window boundary';
        continue;
      }
      boundaryPrevious = entry.s;
      previousRing.set(entry.s, entry);
    }
    let terminalBoundary = boundary && boundary.state && boundary.state !== 'running' && boundary.state !== 'starting' ? boundary : null;
    const sweepSamples = new Map<number, VfCurveSample>();
    let missingSamples = false;
    const clocks: number[] = [];
    const volts: number[] = [];
    const temps: number[] = [];
    let maxGateTemp: number | null = null;
    const vramTemps: number[] = [];
    let observedVramMhz: number | null = null;
    let baseSamples: number | null = null;
    let baseChecks: number | null = null;
    let baseBytes: number | null = null;
    let latestBytes: number | null = null;
    let publishedBytesPerSec: number | null = null;
    let baseSubmits: number | null = null;
    let latestSubmits: number | null = null;
    // Render faults are cumulative on the run: only the faults that appeared
    // after this window's boundary belong to it. A fault with no runId is
    // accepted (an older host), one from another run is not.
    const ownRenderFaults = (sample: VfUndervoltWindow | null | undefined): AutoOcRenderFault[] => {
      // The host writes faults both top-level and inside abortDetails; read
      // both forms and de-duplicate so the boundary delta stays a count.
      const all = [
        ...(Array.isArray(sample?.renderFaults) ? sample!.renderFaults! : []),
        ...(Array.isArray(sample?.abortDetails?.renderFaults) ? sample!.abortDetails!.renderFaults! : []),
      ].filter((fault) => fault && (fault.runId == null || fault.runId === sessionId));
      const seen = new Set<string>();
      return all.filter((fault) => {
        const key = fault.kind + '|' + fault.at + '|' + fault.runId;
        if (seen.has(key)) return false;
        seen.add(key);
        return true;
      });
    };
    const renderFaultsAtBoundary = ownRenderFaults(boundary).length;
    let samples = 0;
    let checks = 0;
    let terminalAt: number | null = null;
    let throttled = false;
    const startedAt = api.now();
    const windowStartedAtWall = Date.now();
    const deadline = startedAt + seconds * 1000;
    // The host clamps a run's duration UP to its own minimum (10 s) and can
    // publish the terminal status after this window's deadline. Keep polling
    // through a short grace: `poll()` keeps the last sample (the terminal one,
    // when it arrives) in `lastWindow`, so the window's verdict is the native
    // verdict instead of a stale "running" snapshot.
    const cutoff = deadline + VF_UNDERVOLT_TERMINAL_GRACE_MS;
    let artifactStopped = false;
    const stopOnFreshArtifact = async (sample: VfUndervoltWindow | null): Promise<boolean> => {
      if (!sample) return false;
      const base = counterBoundary?.artifactErrorCount ?? boundary?.artifactErrorCount;
      const current = sample.artifactErrorCount;
      const fresh = typeof base === 'number' && Number.isFinite(base)
        && typeof current === 'number' && Number.isFinite(current) && current > base;
      if (!fresh && sample.abortReason !== 'artifact-error') return false;
      if (sessionId) {
        try { await api.cancelSession(sessionId); }
        catch (error) { status.cleanupPending = true; throw error; }
      }
      sessionEnded = true;
      sessionEndDetail = 'A fresh artifact mismatch stopped the ' + label + ' window.';
      artifactStopped = true;
      return true;
    };
    await stopOnFreshArtifact(boundary);
    while (!artifactStopped && api.now() < cutoff) {
      if (options.isCancelled()) { cancelled = true; break; }
      if (!terminalBoundary) await options.sleep(pollMs);
      const sample = terminalBoundary ?? await poll(sessionId ?? '');
      const fromBoundary = terminalBoundary !== null;
      terminalBoundary = null;
      if (!sample) continue;
      if (await stopOnFreshArtifact(sample)) break;
      const state = sample.state ?? 'running';
      if (!Array.isArray(sample.curveSamples)) missingSamples = true;
      else if (!fromBoundary) {
        const nextRing = new Map<number, VfCurveSample>();
        let nextMax = -Infinity;
        for (const entry of sample.curveSamples) {
          if (!Number.isSafeInteger(entry?.s) || entry.s <= nextMax) {
            sequenceProblem = 'inconsistent sample sequence';
            continue;
          }
          const previous = previousRing.get(entry.s);
          if ((!previous && entry.s <= highSeq)
            || (previous && (previous.l !== entry.l || previous.f !== entry.f))) {
            sequenceProblem = 'inconsistent sample sequence';
          }
          nextRing.set(entry.s, entry);
          nextMax = Math.max(nextMax, entry.s);
          if (entry.s > windowStartSeq && Number.isFinite(entry.f)
            && (entry.l === 'h' || entry.l === 'm' || entry.l === 'l')) sweepSamples.set(entry.s, entry);
        }
        if (nextMax < highSeq) sequenceProblem = 'sample sequence maximum regressed';
        highSeq = Math.max(highSeq, nextMax);
        previousRing = nextRing;
      }
      const throttle = sample.throttle;
      if (typeof throttle === 'number' ? throttle !== 0 : throttle && Object.values(throttle).some(Boolean)) throttled = true;
      if (baseSamples === null) baseSamples = Number(sample.sampleCount ?? 0);
      if (baseChecks === null) baseChecks = Number(sample.artifactChecks ?? 0);
      const clock = sample.gpuClockMhz == null ? null : num(sample.gpuClockMhz);
      if (clock !== null) clocks.push(clock);
      const volt = sample.gpuVoltageV == null ? null : num(sample.gpuVoltageV);
      if (volt !== null) volts.push(volt);
      const temp = num(sample.tempC);
      if (temp !== null) temps.push(temp);
      if (sample.tempC != null && temp !== null) maxGateTemp = maxGateTemp === null ? temp : Math.max(maxGateTemp, temp);
      const vramClock = sample.vramClockMhz == null ? null : num(sample.vramClockMhz);
      if (vramClock !== null) observedVramMhz = vramClock;
      const vramTemp = num(sample.vramTempC);
      if (vramTemp !== null) vramTemps.push(vramTemp);
      const bytes = num(sample.workloadUniqueBytes);
      if (baseBytes === null) baseBytes = bytes;
      if (bytes !== null) latestBytes = bytes;
      const published = num(sample.workloadUniqueBytesPerSec);
      if (published !== null) publishedBytesPerSec = published;
      // Number(null) is 0: an absent counter is UNAVAILABLE, never zero.
      const submits = sample.workloadSubmits == null ? null : num(sample.workloadSubmits);
      if (baseSubmits === null) baseSubmits = submits;
      if (submits !== null) latestSubmits = submits;
      samples = Math.max(0, Number(sample.sampleCount ?? 0) - baseSamples);
      checks = Math.max(0, Number(sample.artifactChecks ?? 0) - baseChecks);
      if (state !== 'running' && state !== 'starting') { terminalAt = api.now(); break; }
    }
    // Close the live window explicitly; the last scheduled poll can precede
    // the host publishing a fault. Never replace an already observed terminal.
    if (!cancelled && !artifactStopped && terminalAt === null) {
      const closeout = await poll(sessionId ?? '');
      if (closeout && closeout.state && closeout.state !== 'running' && closeout.state !== 'starting') {
        terminalAt = api.now();
      }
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
    // window's traffic; a published since-start rate cannot prove this window.
    const stress = autoOcStressEvidence({
      minBytesPerSec: lastWindow?.loadProfile === 'curve-sweep'
        ? AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC * CURVE_SWEEP_STRESS_FRACTION : null,
      uniqueBytes: baseBytes !== null && latestBytes !== null
        ? Math.max(0, latestBytes - baseBytes) : null,
      elapsedMs,
      publishedBytesPerSec,
      checksPerSec: elapsedMs > 0 ? checks / (elapsedMs / 1000) : null,
    });
    // Probe provenance: what the readback actually covered in THIS window.
    // `checks` is the window-local delta, `submits` the workload's own delta.
    const submits = baseSubmits !== null && latestSubmits !== null
      ? Math.max(0, latestSubmits - baseSubmits) : null;
    const bandsPerCheck = Number.isFinite(Number(lastWindow?.workloadProbeBandsPerCheck))
      && Number(lastWindow?.workloadProbeBandsPerCheck) >= 1
      ? Math.min(16, Math.floor(Number(lastWindow?.workloadProbeBandsPerCheck)))
      : undefined;
    const cycleSubmissions = Number.isFinite(Number(lastWindow?.workloadProbeCycleSubmissions))
      && Number(lastWindow?.workloadProbeCycleSubmissions) >= 1
      ? Math.floor(Number(lastWindow?.workloadProbeCycleSubmissions)) : undefined;
    const coverage = vramProbeCoverage({ checks, submits, elapsedMs, bandsPerCheck, cycleSubmissions });
    const computeOracle = typeof lastWindow?.workloadProbeComputeOracle === 'string'
      && lastWindow.workloadProbeComputeOracle.length > 0 ? lastWindow.workloadProbeComputeOracle : 'not-measured';
    const probe: VfProbeEvidence = {
      checks: coverage.checks, covered: coverage.ok, coverageReason: coverage.reason,
      checkRate: coverage.checkRate, submits: coverage.submits,
      requiredChecks: coverage.requiredChecks, requiredSubmits: coverage.requiredSubmits,
      submissionsKnown: coverage.submissionsKnown,
      bandsPerCheck: bandsPerCheck ?? VRAM_PROBE_BANDS_PER_CHECK_FALLBACK,
      cycleSubmissions: cycleSubmissions ?? VRAM_PROBE_CYCLE_SUBMISSIONS_FALLBACK,
      computeOracle,
      // The native failure object is the FIRST of the run: attach it only to a
      // window that actually recorded a fresh artifact, never to a later
      // clean window that would inherit an older rung's attribution.
      artifactFailure: (Number(lastWindow?.artifactErrorCount ?? 0)
          > Number(counterBoundary?.artifactErrorCount ?? boundary?.artifactErrorCount ?? 0)
        || lastWindow?.abortReason === 'artifact-error')
        ? lastWindow?.workloadArtifactFailure ?? null : null,
    };
    const freshRenderFaults = ownRenderFaults(lastWindow);
    const renderFault = freshRenderFaults.length > renderFaultsAtBoundary
      ? freshRenderFaults[freshRenderFaults.length - 1] : null;

    const faultBoundary = counterBoundary ? { ...boundary, ...counterBoundary, sampleCount: boundary?.sampleCount, artifactChecks: boundary?.artifactChecks } : boundary;
    const health = diagnose({ clocks, samples, checks, vramEvidence, tdrEvidence: tdrFailure(lastWindow, faultBoundary) });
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
    if (isFinalValidation || lastWindow?.abortReason === 'curve-coverage-unverified') validationFinished = true;
    const sweepValues = [...sweepSamples.values()];
    const levels = new Set(sweepValues.map((entry) => entry.l)).size;
    const frequencies = sweepValues.map((entry) => entry.f);
    const range = frequencies.length ? Math.max(...frequencies) - Math.min(...frequencies) : 0;
    // Compare the window-local slice with native session coverage for display only.
    const nativeGate = vfUndervoltCoverageEvidence({ loadProfile: lastWindow?.loadProfile, curveCoverage: lastWindow?.curveCoverage });
    const sliceReason = sequenceProblem ?? (missingSamples ? 'window samples unavailable'
      : sweepValues.length < 8 ? 'not enough samples in this window'
        : levels < VF_UNDERVOLT_CURVE_MIN_LEVELS ? 'too few clock levels in this window'
          : range < VF_UNDERVOLT_CURVE_SPREAD_MIN_MHZ ? 'clock spread too small in this window' : null);
    const terminalMissing = isFinalValidation && !(lastWindow?.state === 'completed' && lastWindow.outcome === 'passed');
    const notes: string[] = [];
    if (lastWindow?.loadProfile === 'autonomous') notes.push('sweep not applicable (autonomous workload)');
    else if (sliceReason) notes.push('sweep unverified (window slice: ' + sliceReason + ')');
    if (!nativeGate.covered) notes.push((isFinalValidation && !sliceReason ? 'native session gate disagreed: ' : 'native session: ') + nativeGate.note);
    if (lastWindow?.abortReason === 'curve-coverage-unverified') notes.push('native session reported incomplete coverage');
    const nativeCoverage = lastWindow?.curveCoverage;
    notes.push('native ' + (lastWindow?.loadProfile === 'autonomous' ? 'sweep not applicable' : nativeCoverage?.covered === true ? 'covered' : 'unverified')
      + ' / ' + (nativeCoverage?.clockSpreadMhz ?? 'unknown') + ' MHz / '
      + (nativeCoverage?.clockLevels ?? 'unknown') + ' levels'
      + ' / samples h:' + (nativeCoverage?.samples?.h ?? '?') + ' m:' + (nativeCoverage?.samples?.m ?? '?') + ' l:' + (nativeCoverage?.samples?.l ?? '?')
      + ' / cycle ' + (nativeCoverage?.cycleMs ?? '?') + ' ms / intensity ' + (nativeCoverage?.intensity ?? '?'));
    currentEvidence = { sweep: notes.join('; '), reach: '' };
    windowTerminalGate = { ok: !terminalMissing, blocking: terminalMissing
      ? lastWindow?.state === 'completed' && typeof lastWindow.outcome === 'string' && lastWindow.outcome.trim()
        ? 'Validation unverified: host validation completed without a passing result.'
        : 'Validation unverified: host validation not finished.' : null };
    // Keep sample proof window-local, but bracket hardware counters from before the write.
    const shared = classifyWindow(buildVfWindowInput(faultBoundary, lastWindow, {
      tempC: maxGateTemp, temperatureLimitC: abortC,
      baseBytes, latestBytes, elapsedMs, publishedBytesPerSec,
      allocationComplete: lastWindow?.vramAllocationComplete ?? null,
      terminalAbortReason: lastWindow?.state === 'aborted' ? lastWindow.abortReason ?? null : null,
    }));
    const sharedCauses: RowCause[] = [];
    if (shared.cause === 'health' || shared.cause === 'artifact-abort') {
      if (shared.cause === 'artifact-abort' || Number(lastWindow?.artifactErrorCount ?? 0) > Number(faultBoundary?.artifactErrorCount ?? 0)) sharedCauses.push({ kind: 'artifact' });
      if (Number(lastWindow?.tdrCount ?? 0) > Number(faultBoundary?.tdrCount ?? 0)) sharedCauses.push({ kind: 'tdr' });
      if (Number(lastWindow?.wheaErrorCount ?? 0) > Number(faultBoundary?.wheaErrorCount ?? 0)) sharedCauses.push({ kind: 'whea' });
    } else if (shared.cause === 'threshold') sharedCauses.push({ kind: 'threshold' });
    else if (shared.cause === 'allocation') sharedCauses.push({ kind: 'allocation-incomplete' });
    else if (shared.cause === 'load') {
      const floor = Math.round(AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC * (lastWindow?.loadProfile === 'curve-sweep' ? CURVE_SWEEP_STRESS_FRACTION : 1) / 1e9);
      sharedCauses.push({ kind: 'load-collapse', text: (Number(stress.bytesPerSec) / 1e9).toFixed(1) + ' GB/s below ' + floor + ' GB/s floor' });
    }
    if (vramEvidence && Number(lastWindow?.thresholdBreaches ?? 0) > Number(faultBoundary?.thresholdBreaches ?? 0)
      && !sharedCauses.some((cause) => cause.kind === 'threshold')) sharedCauses.push({ kind: 'threshold' });
    const newHardEvent = vramEvidence && (
      Number(lastWindow?.tdrCount ?? 0) > Number(faultBoundary?.tdrCount ?? 0)
      || Number(lastWindow?.wheaErrorCount ?? 0) > Number(faultBoundary?.wheaErrorCount ?? 0));
    const verdict = health?.detail ?? early ?? (newHardEvent ? 'a new TDR or WHEA event occurred.' : null);
    const causes: RowCause[] = health ? [...health.causes] : [];
    if (early && !health) causes.push({ kind: 'early-session-end', text: 'session ended after ' + Math.max(0, Math.round((observedEndMs ?? 0) / 1000)) + ' s of ' + seconds + ' s' });
    if (!health && newHardEvent) {
      if (Number(lastWindow?.tdrCount ?? 0) > Number(faultBoundary?.tdrCount ?? 0)) causes.push({ kind: 'tdr' });
      if (Number(lastWindow?.wheaErrorCount ?? 0) > Number(faultBoundary?.wheaErrorCount ?? 0)) causes.push({ kind: 'whea' });
    }
    const tdr = tdrFailure(lastWindow, faultBoundary);
    const wheaDelta = Number(lastWindow?.wheaErrorCount ?? 0) > Number(faultBoundary?.wheaErrorCount ?? 0);
    const otherHard = (health ? otherHardFailure() : false) || (vramEvidence && wheaDelta)
      || (vramEvidence && tdrFailure(lastWindow, faultBoundary) && Number(lastWindow?.driverFaultCount ?? 0) > Number(faultBoundary?.driverFaultCount ?? 0));
    const hard = otherHard || (tdr && consecutiveFailures >= 3);
    if (verdict && !soft) abort(label + ': ' + verdict);
    const meanClockMhz = mean(clocks);
    const baselineWindow = label.startsWith('baseline ');
    const candidateWindow = /^UV −\d+ mV$/.test(label) || label === 'retest' || label === 'coverage retest';
    if (baselineWindow || candidateWindow || isFinalValidation) {
      const baselineMeanMhz = status.baselineMeanMhz;
      const noiseBandMhz = status.meanNoiseMhz;
      const entry: VfClockHoldEvidence = {
        window: isFinalValidation ? 'validation' : baselineWindow ? 'baseline' : 'candidate',
        label: isFinalValidation ? (label === 'validation' ? 'validation' : 'validation retest') : label,
        runId: clockEvidenceCode(sessionId), meanClockMhz, baselineMeanMhz, noiseBandMhz,
        clockHolds: baselineWindow || meanClockMhz === null || baselineMeanMhz === null || noiseBandMhz === null
          ? null : meanClockMhz >= baselineMeanMhz - noiseBandMhz,
        state: clockEvidenceCode(lastWindow?.state), outcome: clockEvidenceCode(lastWindow?.outcome),
        abortReason: clockEvidenceCode(lastWindow?.abortReason), clockLevels: levels,
        sliceIssue: sliceReason,
        probe: { covered: probe.covered, reason: probe.coverageReason, checks: probe.checks, requiredChecks: probe.requiredChecks,
          submits: probe.submits, requiredSubmits: probe.requiredSubmits, submissionsKnown: probe.submissionsKnown },
      };
      const entries = status.clockHoldEvidence ?? (status.clockHoldEvidence = []);
      if (entries.length >= 32) {
        const oldestTuned = entries.findIndex((item) => item.window !== 'baseline');
        entries.splice(oldestTuned < 0 ? 0 : oldestTuned, 1);
      }
      entries.push(entry);
    }
    return {
      causes,
      sharedCause: shared.cause, sharedCauses,
      allocationFailed: shared.allocationFailed,
      windowEvidence: currentEvidence, throttled, clockLevels: levels,
      clockRangeMhz: range, loadProfile: lastWindow?.loadProfile ?? null,
      meanClockMhz, maxClockMhz: max(clocks),
      spreadMhz: clocks.length > 1 ? Math.round((Math.max(...clocks) - Math.min(...clocks)) * 10) / 10 : null,
      measuredVoltageV: mean(volts), tempC: mean(temps), vramTempC: mean(vramTemps), observedVramMhz,
      samples, artifactChecks: checks, stress, elapsedMs, probe, renderFault,
      fatal: verdict, hard, tdr, otherHard, cancelled,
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
   * driver's own legal solution. The candidate's fate is the clock-hold check
   * against the REQUESTED rung, which runs in the window stage.
   */
  /**
   * Whether a read-back curve is the requested curve already live: exact
   * restore equality, the native silent-no-op shape (same frequencies and
   * relative spacing at any origin), or the driver's adopted re-solve
   * within the search allowance. Anything else is a divergent curve.
   */
  const alreadyLiveCurve = (live: VfCurvePoint[] | null | undefined, requested: VfCurvePoint[]): boolean =>
    !!live && (vfRestoreMatches(live, requested)
      || vfCurveShapeMatches(live, requested)
      || vfCurveWithinAdoption(requested, live));
  /**
   * What the driver is holding after a silent no-op:
   * - `already-live`: the requested curve (exact, shape-equal or adopted);
   * - `normalized-lower`: a valid same-length curve whose top is NOT above the
   *   request beyond the adoption allowance - the driver's own normalized or
   *   downward re-solve, which the clock-hold test can still judge;
   * - `divergent-no-response`: unreadable, invalid, a different point count,
   *   or a curve pushed ABOVE the request beyond the allowance.
   */
  type VfApplyState = 'already-live' | 'normalized-lower' | 'divergent-no-response';
  const vfApplyStateOf = (live: VfCurvePoint[] | null | undefined, requested: VfCurvePoint[]): VfApplyState => {
    if (alreadyLiveCurve(live, requested)) return 'already-live';
    if (!live || !validCurve(live) || live.length !== requested.length) return 'divergent-no-response';
    const topOf = (curve: VfCurvePoint[]): number => Math.max(...curve.map((point) => Number(point.freqMhz)));
    const top = topOf(live);
    return Number.isFinite(top) && top <= topOf(requested) + VF_SEARCH_ADOPTION_MHZ
      ? 'normalized-lower' : 'divergent-no-response';
  };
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
    // VF cleanup latch (spec R5): a cleanup-pending envelope is a native
    // PROTECTION stop, never a fresh driver refusal of this candidate.
    // Record it in the shared per-device store first (first failure kept),
    // then abort with truthful copy. The generic refusal below is reserved
    // for genuine native errors / upward refusals.
    const vfDiagnostic = result.vfDiagnostic ?? null;
    const resultDeviceKey = result.deviceKey ?? capture?.deviceKey ?? null;
    recordVfCleanupFromEnvelope({
      ok: result.ok,
      errorCode: result.code ?? undefined,
      vfDiagnostic,
      deviceKey: resultDeviceKey,
      cleanupPending: result.cleanupPending ?? undefined,
    }, resultDeviceKey);
    const cleanupPending = result.cleanupPending === true
      || vfDiagnostic?.code === 'VF_CLEANUP_PENDING'
      || result.code === 'cleanup-pending';
    if (cleanupPending) {
      status.cleanupPending = true;
      status.vfDiagnostic = vfDiagnostic;
      const setterNote = vfDiagnostic !== null && vfDiagnostic.setterCount > 0
        ? ' Custom curve not applied as requested - see diagnostics for write counts.'
        : '';
      abort('Stopped - cleanup pending. ' + label + ' was not applied; this was not a driver refusal.'
        + ' VF cleanup pending - verified stock recovery required.' + setterNote);
      return null;
    }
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
    const vramExcluded = capture.vramExcluded === true;
    const vramPlan = planVramStage(capture.vram ?? { supported: false, current: null, range: null });
    const vramSteps = vramExcluded || vramPlan.skipReason !== null ? [] : vramPlan.steps;
    const plan = buildVfUndervoltPlan(VF_UNDERVOLT_MAX_CANDIDATES, vramSteps);
    status.rows = makeRows(plan);
    status.totalSteps = status.rows.length;
    // The curve walk and the VRAM ladder use separate sessions. Each session
    // has its own budget: the walk's conservative budget also covers all eight
    // VRAM windows and the shared two-retest allowance when re-armed below.
    const sessionSeconds = vfUndervoltSessionSeconds(VF_UNDERVOLT_MAX_CANDIDATES, 0);
    // One probe per submission, the cadence the Auto-OC VRAM stage asks for:
    // the 60 s combined validation must carry checks, and the native readback
    // is already bounded to 1500 ms, so this costs no extra reads on a fast
    // workload while guaranteeing a check inside a slow one.
    const startSessionWithRetry = async (validation = false): Promise<string> => {
      for (let attempt = 0; ; attempt += 1) {
        try {
          // Test distributable: every evidence start and the 60 s combined
          // validation run the autonomous profile. (No start in this runner
          // passes 'curve-sweep'; that profile is only read back from host
          // window reports below.)
          return await api.startSession(validation ? VF_UNDERVOLT_VALIDATION_SEC : sessionSeconds, {
            probeInterval: VF_UNDERVOLT_PROBE_INTERVAL, loadProfile: 'autonomous',
            validation,
          });
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          if (!message.includes('ALREADY_ACTIVE') || attempt >= 5) throw error;
          await options.sleep(250);
        }
      }
    };
    const startSessionWithProbes = (): Promise<string> => startSessionWithRetry();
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
    const ensureValidationSession = async (): Promise<void> => {
      if (sessionId) { try { await api.cancelSession(sessionId); } catch { /* already final */ } }
      lastWindow = null;
      sessionEnded = false;
      sessionEndDetail = null;
      sessionId = await startSessionWithRetry(true);
    };
    prepareWindow = async (isFinalValidation) => {
      try {
        if (isFinalValidation) {
          await ensureValidationSession();
          validationFinished = false;
        } else if (validationFinished) {
          await restartSession();
          validationFinished = false;
        }
      } catch (error) {
        rowState(status.activeIndex, { state: 'failed', detail: error instanceof Error ? error.message : String(error) });
        throw error;
      }
    };
    rowState(0, { state: 'running', detail: 'Starting baseline session...' });
    sessionId = await startSessionWithProbes();
    emit();

    const expectedSamples = Math.max(2, Math.floor((VF_UNDERVOLT_WINDOW_SEC * 1000) / pollMs) - 2);
    const firstBaseline = await (async (): Promise<VfUndervoltRowResult> => {
      rowState(0, { state: 'running', detail: 'Measuring the sustained baseline...' });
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
        rowState(0, { state: 'running', detail: 'Slow window. Retrying the baseline once on a fresh session...' });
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
        if (measured.tdr && !measured.otherHard) {
          fatal = BASELINE_TDR_FATAL;
          rowState(0, { state: 'failed', ...measured, detail: BASELINE_TDR_FATAL });
          throw new Error(BASELINE_TDR_FATAL);
        }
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
        ...status.rows[0], ...measured, causes: coverage.causes, state: coverage.ok ? 'passed' : 'unverified',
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
    const firstNoisy = firstBaseline.samples < expectedSamples;
    let secondBaseline: VfUndervoltRowResult | null = null;
    if (firstNoisy) {
      status.rows.splice(1, 0, {
        id: 'baseline-2', kind: 'baseline', offset: null, vramMhz: null,
        label: 'Baseline 2 (noise retry)', state: 'pending', detail: '',
        meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
        voltageDeltaMv: null, tempC: null, vramTempC: null, observedVramMhz: null, vramDeltaMhz: null, samples: 0, artifactChecks: 0,
        unverified: false, curve: null,
      });
      rowState(1, { state: 'running', detail: 'Noise retry: measuring the baseline again...' });
      const measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 2');
      if (measured.fatal) {
        if (measured.tdr && !measured.otherHard) {
          fatal = BASELINE_TDR_FATAL;
          rowState(1, { state: 'failed', ...measured, detail: BASELINE_TDR_FATAL });
          throw new Error(BASELINE_TDR_FATAL);
        }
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
        ...status.rows[1], ...measured, causes: coverage.causes, state: coverage.ok ? 'passed' : 'unverified',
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
    const noise = vfUndervoltNoise(b0, b1, firstBaseline.spreadMhz, secondBaseline?.spreadMhz);
    const band = noise.meanNoiseMhz;
    const baselineRows = firstNoisy ? 2 : 1;
    status.baselineMeanMhz = obs0;
    status.noiseMhz = band;
    status.meanNoiseMhz = band;
    for (const entry of status.clockHoldEvidence ?? []) {
      if (entry.window === 'baseline') { entry.baselineMeanMhz = obs0; entry.noiseBandMhz = band; }
    }
    status.clockRangeMhz = noise.clockRangeMhz;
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
     * The curve to step back to from the winner: the last ACCEPTED rung BELOW
     * it in the passing list (object identity, else curve match), or the stock
     * curve when the winner was the first rung / stock / unmatched. Never an
     * arithmetic edit of the winner curve.
     */
    const stepBackCurveFor = (winner: Best): VfCurvePoint[] => {
      const sameCurve = (a: VfCurvePoint[], b: VfCurvePoint[]): boolean =>
        a.length === b.length && a.every((point, index) =>
          Number(point.voltageV) === Number(b[index]?.voltageV)
          && Number(point.freqMhz) === Number(b[index]?.freqMhz));
      let index = passing.indexOf(winner);
      if (index < 0) index = passing.findIndex((entry) => sameCurve(entry.curve, winner.curve));
      if (index <= 0) return cloneCurve(stock);
      return cloneCurve(passing[index - 1].curve);
    };
    /**
     * The curve the run CONTINUES with after a soft candidate failure: the
     * last PASSING candidate, or the captured stock curve when none passed.
     * The failing candidate is already live, so this is a verified step-back -
     * never a new tuning claim.
     */
    const restoreAcceptedUv = async (): Promise<Best> => {
      const curve = best?.curve ?? stock;
      const live = await api.readCurve().catch(() => null);
      if (!alreadyLiveCurve(live, curve)) {
        const applied = await applyCurve(curve, live ?? capture?.live ?? stock, best ? 'UV step-back' : 'stock UV');
        if (!applied) throw new Error(fatal ?? 'the accepted UV curve could not be applied.');
        // A silent no-op is only acceptable when the accepted curve is
        // already live (exact, shape-equal, or within adoption): otherwise
        // the step-back did not happen.
        if (applied.ignored && !alreadyLiveCurve(applied.curve, curve)) {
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
        if (applied.ignored && !alreadyLiveCurve(applied.curve, candidate.curve)) {
          throw new Error('the driver ignored the UV step-back.');
        }
        const label = 'UV −' + candidate.targetMv + ' mV';
        const row = status.rows.length;
        status.rows.push({
          id: 'retest-' + row, kind: 'validation', offset: null, vramMhz: null,
          label: 'Retest 60 s · ' + label, state: 'running', detail: '',
          meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
          voltageDeltaMv: candidate.deltaMv, tempC: null, vramTempC: null, observedVramMhz: null, vramDeltaMhz: null, samples: 0,
          artifactChecks: 0, unverified: false, curve: applied.curve,
        });
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'retest', true);
        if (sessionEnded && !retest.tdr) throw new Error(sessionEndDetail ?? 'the Stability session ended during the retest.');
        const holds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const coverage = coverageVerdict({
          samples: retest.samples, checks: retest.artifactChecks,
          maxClockMhz: retest.maxClockMhz, stress: retest.stress,
          requestedRungMhz: reachRungOf(candidate.requested),
        });
        const ok = !retest.fatal && !retest.cancelled && holds && coverage.ok;
        status.rows[row] = {
          ...status.rows[row], ...retest, causes: retest.fatal ? retest.causes : [...(!holds ? [{ kind: 'clock-loss' as const }] : []), ...coverage.causes],
          state: ok ? 'passed' : retest.fatal || !holds ? 'failed' : 'unverified',
          unverified: !ok && !retest.fatal && holds,
          curve: applied.curve,
          detail: retest.fatal ? retest.fatal
            : !holds ? 'The reverted candidate lost the stock clock during the 60 s retest.' + (coverage.ok ? '' : ' ' + coverage.blocking)
              : coverage.ok
                ? 'Retest held the stock clock (' + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                : 'The reverted candidate is not verified: ' + coverage.blocking,
        };
        emit();
        if (retest.cancelled) { cancelled = true; throw new Error('cancelled'); }
        if (retest.tdr || retest.sharedCause === 'thermal') throw new Error(retest.fatal ?? 'A fatal event ended the UV retest.');
        if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the UV retest.');
        if (ok) { consecutiveFailures = 0; return candidate; }
        consecutiveFailures += 1;
        passing.pop();
        candidate = passing.length > 0 ? passing[passing.length - 1]
          : (candidate.deltaMv !== 0
            ? { curve: stock, requested: stock, mean: obs0, deltaMv: 0, measured: false, targetMv: 0 }
            : null);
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
      rowState(index, { state: 'running', curve: candidate.curve, detail: 'Applying UV candidate...' });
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
      if (window.tdr || window.sharedCause === 'thermal') {
        const detail = window.fatal ?? 'A fatal event ended the UV candidate.';
        rowState(index, { ...window, state: 'failed', causes: window.tdr ? [{ kind: 'tdr' }] : window.sharedCauses, detail });
        throw new Error(detail);
      }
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
        ...status.rows[index], ...window, causes: window.fatal ? window.causes : [...(!maintains ? [{ kind: 'clock-loss' as const }] : []), ...(delta === null || delta <= 0 ? [{ kind: 'other' as const, text: delta === null ? 'No voltage effect could be measured or derived' : 'No voltage reduction' }] : []), ...coverage.causes], curve: effective, voltageDeltaMv: delta,
        measuredVoltageV: measured ? window.measuredVoltageV : null,
        state: window.fatal || window.cancelled ? 'failed' : passed ? 'passed'
          : holdsAndLowers ? 'unverified' : 'failed',
        unverified: holdsAndLowers && !coverage.ok,
        detail: window.fatal ? window.fatal
          : !maintains ? 'Lost the stock clock by more than the noise band; the walk stops.' + (delta === null ? ' No voltage effect could be measured or derived.' : delta <= 0 ? ' No voltage reduction.' : '') + (coverage.ok ? '' : ' ' + coverage.blocking)
            : delta === null ? 'No voltage effect could be measured or derived; the walk stops.' + (coverage.ok ? '' : ' ' + coverage.blocking)
              : delta <= 0 ? 'No voltage reduction; the walk stops.' + (coverage.ok ? '' : ' ' + coverage.blocking)
                : !coverage.ok ? 'The candidate is not verified: ' + coverage.blocking
                  : (() => {
                    const lift = vfCurveLiftCopy(stock, effective);
                    return (lift ? lift + '. ' : '')
                      + 'Held the stock clock at ' + Math.abs(delta) + ' mV less'
                      + (measured ? ' (measured)' : ' (derived)')
                      + (candidate.bestAvailable ? ' - best available step.' : '.')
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
          state: 'unverified', unverified: true, causes: coverage.causes,
          detail: 'The candidate is not verified: ' + coverage.blocking
            + ' The run has spent its same-tuple retests.',
        });
        const retestedBest = await retestCandidate(best, effective);
        if (retestedBest) best = retestedBest;
        stoppedByLimit = true;
        break;
      }
      if (!coverage.ok && canRetest()) {
        // A window can miss its probe/load evidence without the setting
        // being bad. One 60 s retest of the SAME tuple decides; only a retest
        // that still lacks evidence rejects the candidate.
        retestsUsed += 1;
        const retestRow = status.rows.length;
        status.rows.push({
          id: 'coverage-retest-' + retestRow, kind: 'validation', offset: null, vramMhz: null,
          label: 'Retest 60 s · coverage · UV −' + candidate.targetMv + ' mV', state: 'running', detail: '',
          meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
          voltageDeltaMv: delta, tempC: null, vramTempC: null, observedVramMhz: null, vramDeltaMhz: null, samples: 0,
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
          ...status.rows[retestRow], ...retest, causes: retest.fatal ? retest.causes : [...(!retestHolds ? [{ kind: 'clock-loss' as const }] : []), ...retestCoverage.causes], curve: candidate.curve, voltageDeltaMv: delta,
          state: retestOk ? 'passed' : retest.fatal || !retestHolds ? 'failed' : 'unverified',
          unverified: !retestOk && !retest.fatal && retestHolds,
          detail: retest.fatal ? retest.fatal
            : !retestHolds ? 'The candidate lost the stock clock during the 60 s coverage retest.' + (retestCoverage.ok ? '' : ' ' + retestCoverage.blocking)
              : retestCoverage.ok
                ? 'The coverage retest held the stock clock (' + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                : 'The 60 s retest still lacks evidence: ' + retestCoverage.blocking,
        };
        emit();
        if (retest.cancelled) { cancelled = true; throw new Error('cancelled'); }
        if (retest.tdr || retest.sharedCause === 'thermal') throw new Error(retest.fatal ?? 'A fatal event ended the UV coverage retest.');
        if (retest.hard) throw new Error(retest.fatal ?? 'a hard hardware event ended the UV coverage retest.');
        if (!retestOk) {
          rowState(index, { state: 'unverified', unverified: true, causes: coverage.causes,
            detail: 'The candidate is not verified: ' + coverage.blocking
              + ' A 60 s retest did not add the missing evidence.' });
          await ensureLiveSession();
          const retestedBest = await retestCandidate(best, effective);
          if (retestedBest) best = retestedBest;
          stoppedByLimit = true;
          break;
        }
        rowState(index, { state: 'passed', unverified: false, ...retest, detail: status.rows[index].detail + ' A 60 s retest confirmed it ('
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

    // Re-arm the host duration before the VRAM stage; the full eight-rung
    // ladder cannot share a single 900 s session with the curve walk.
    if (vramSteps.length > 0) await restartSession();

    // VRAM stage: the same 25 MHz steps as the other modes, on the short
    // 12 s VRAM screen window (the 60 s final validation is the proof).
    const vramRowStart = baselineRows + VF_UNDERVOLT_MAX_CANDIDATES;
    const vramStock = Number(vramPlan.current ?? capture.vramMhz ?? 0);
    const vramStep = Math.max(1, Number(vramPlan.stepSize ?? AUTO_OC_VRAM_STEP_MHZ));
    const capturedVram = typeof capture.vramMhz === 'number' && Number.isFinite(capture.vramMhz)
      ? capture.vramMhz : null;
    const vramStart = capturedVram ?? vramStock;
    const VRAM_TOLERANCE_MHZ = 0.5;
    const vramMatches = (observed: number | null, expected: number | null, tolerance = VRAM_TOLERANCE_MHZ): boolean =>
      observed !== null && expected !== null
        && Number.isFinite(observed) && Number.isFinite(expected)
        && Math.abs(observed - expected) <= tolerance;
    /**
     * VRAM is TRACKED only when this host can WRITE and READ it back AND the
     * run has a finite value for it: Number(null) is 0, which used to make a
     * VF-only host demand a fabricated 0 MHz read-back.
     */
    const vramTracked = !vramExcluded && (vramSteps.length > 0 || capturedVram !== null)
      && typeof api.applyVram === 'function' && typeof api.readVram === 'function';
    /** The last value a VRAM window PROVED. Only a verified write moves it. */
    let lastGoodVram = vramStart;
    const verifiedVram: number[] = [];
    /** Rungs whose own window passed but which were DEMOTED after the next
     *  rung failed an artifact: they may be saved only after a fresh window or
     *  the final 60 s validation re-proves them. */
    const demotedRungs = new Set<number>();
    /** Probe provenance of the last window run for a row, so a later
     *  failVramStep keeps it instead of dropping it. */
    const probeByRow = new Map<number, VfProbeEvidence>();
    let vramStopped = false;
    let vramStopReason: string | null = null;
    /** A fatal TDR during a rung was followed by a verified recovery and the
     *  prior tuple is being re-validated. The failed rung is never retried. */
    let tdrSalvage: { failed: number; capped: number; detail: string } | null = null;
    // Read through a function: the value is assigned inside a closure, which
    // the compiler's flow analysis cannot see.
    const tdrSalvageEvidence = (): { failed: number; capped: number; detail: string } | null => tdrSalvage;
    let closedVram: { index: number; step: number; prior: number; snapshot: VfUndervoltWindow } | null = null;
    /**
     * Write one VRAM value and require the driver to READ IT BACK. A setter
     * that answered with another number, or a read-back that could not be
     * read, is a failed write - never a silent success, and never a value this
     * run will later save as its tuple.
     */
    const setVram = async (value: number, label: string, tolerance = VRAM_TOLERANCE_MHZ): Promise<void> => {
      if (!api.applyVram) throw new Error(label + ' needs a VRAM write, which this host does not expose.');
      let reported: number;
      try {
        reported = await boundedVram(api.applyVram(value), label + ' write');
      } catch (error) {
        throw new Error(label + ' was refused: ' + (error instanceof Error ? error.message : String(error)));
      }
      const live = api.readVram ? await boundedVram(api.readVram(), label + ' read-back').catch((error) => {
        if (vramOperationUncertain) throw error;
        return null;
      }) : null;
      if (!vramMatches(reported, value, tolerance) || !vramMatches(live, value, tolerance)) {
        throw new Error(label + ' did not read back (wrote ' + value + ' MHz, the driver reports '
          + (live === null ? 'nothing' : live + ' MHz') + ').');
      }
    };
    /** What the driver currently holds, or null when it cannot be read. */
    const readVramNow = async (): Promise<number | null> => {
      if (typeof api.readVram !== 'function') return null;
      return await boundedVram(api.readVram(), 'VRAM read-back').catch((error) => {
        if (vramOperationUncertain) throw error;
        return null;
      });
    };
    /**
     * Make the driver HOLD a value, verified. Already-there is confirmed by a
     * read (never assumed): a previous tuple may have left the clock somewhere
     * this run's own bookkeeping did not expect.
     */
    const ensureVram = async (value: number, label: string, tolerance = VRAM_TOLERANCE_MHZ): Promise<void> => {
      if (!vramTracked) return;
      if (vramMatches(await readVramNow(), value, tolerance)) return;
      await setVram(value, label, tolerance);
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
      state: 'failed' | 'unverified', causes: RowCause[] = [{ kind: 'other' }],
      artifact = causes.some((cause) => cause.kind === 'artifact'),
    ): Promise<boolean> => {
      if (vramOperationUncertain) return false;
      // Step-back epistemics: an artifact at rung N discredits rung N-1's
      // short VRAM pass too. Demote it (and drop it from the fallback list) so it
      // can only be saved after a FRESH window or the final validation.
      if (artifact && priorGood !== vramStart) {
        const failedRung = verifiedVram.lastIndexOf(priorGood);
        if (failedRung >= 0) verifiedVram.splice(failedRung, 1);
        demotedRungs.add(priorGood);
        for (let row = index - 1; row >= vramRowStart; row -= 1) {
          const candidate = status.rows[row];
          if (candidate?.kind === 'vram' && candidate.vramMhz !== null
            && Math.abs(candidate.vramMhz - priorGood) < 0.5 && candidate.state === 'passed') {
            status.rows[row] = {
              ...candidate, state: 'unverified', unverified: true,
              causes: [...(candidate.causes ?? []), { kind: 'artifact', text: 'next rung failed an artifact' }],
              detail: candidate.detail + ' Demoted: the next VRAM rung failed a render-integrity check; this rung needs a fresh window or the final validation before it can be saved.',
            };
            break;
          }
        }
      }
      let restored = true;
      try { await stepBackVram(priorGood); } catch { restored = false; status.cleanupPending = true; }
      vramStopReason = 'VRAM ' + step + ' MHz ' + state + ': ' + clause(reason)
        + (priorGood === vramStart ? ' No passing VRAM rung; retained the pre-sweep baseline ' : ' Retained the last passing rung ')
        + priorGood + ' MHz.';
      const probe = probeByRow.get(index) ?? null;
      const attribution = probe?.artifactFailure
        ? ' Probe attribution: ' + [
          probe.artifactFailure.bandProbeFailed ? 'lagged band probe failed' : null,
          probe.artifactFailure.aluOracleFailed ? 'exact-ALU oracle failed' : null,
          probe.artifactFailure.target != null
            ? 'target ' + probe.artifactFailure.target + ' band ' + probe.artifactFailure.bandStart
              + ' tick ' + probe.artifactFailure.bandTick : null,
        ].filter((part): part is string => !!part).join(', ') + '.'
        : '';
      rowState(index, {
        state, causes, vramMhz: step, probeEvidence: probe,
        detail: 'VRAM ' + step + ' MHz failed: ' + clause(reason) + attribution
          + (restored
            ? ' Stepped back to ' + priorGood + ' MHz; validating the combined ' + priorGood
              + ' MHz + UV −' + acceptedBest.targetMv + ' mV tuple.'
            : ' The step-back to ' + priorGood + ' MHz could not be verified.'),
      });
      return restored;
    };
    const checkClosedVram = async (beforeWrite?: VfUndervoltWindow): Promise<boolean> => {
      const closed = closedVram;
      if (!closed || !sessionId) return false;
      const current = beforeWrite ?? await poll(sessionId);
      if (!current) return false;
      const reason = current.state === 'aborted' ? current.abortReason : null;
      const hard = reason === 'driver-fault' || reason === 'tdr' || reason === 'whea'
        || Number(current.driverFaultCount ?? 0) > Number(closed.snapshot.driverFaultCount ?? 0)
        || Number(current.tdrCount ?? 0) > Number(closed.snapshot.tdrCount ?? 0)
        || Number(current.wheaErrorCount ?? 0) > Number(closed.snapshot.wheaErrorCount ?? 0);
      const fault = hard || reason === 'artifact-error'
        || Number(current.artifactErrorCount ?? 0) > Number(closed.snapshot.artifactErrorCount ?? 0)
        || Number(current.thresholdBreaches ?? 0) > Number(closed.snapshot.thresholdBreaches ?? 0);
      if (!fault) return false;
      const causes: RowCause[] = [];
      if (reason === 'artifact-error' || Number(current.artifactErrorCount ?? 0) > Number(closed.snapshot.artifactErrorCount ?? 0)) causes.push({ kind: 'artifact' });
      if (reason === 'tdr' || Number(current.tdrCount ?? 0) > Number(closed.snapshot.tdrCount ?? 0)) causes.push({ kind: 'tdr' });
      if (reason === 'whea' || Number(current.wheaErrorCount ?? 0) > Number(closed.snapshot.wheaErrorCount ?? 0)) causes.push({ kind: 'whea' });
      if (reason === 'driver-fault' || Number(current.driverFaultCount ?? 0) > Number(closed.snapshot.driverFaultCount ?? 0)) causes.push({ kind: 'driver-fault' });
      if (Number(current.thresholdBreaches ?? 0) > Number(closed.snapshot.thresholdBreaches ?? 0)) causes.push({ kind: 'threshold' });
      const fatalInGap = reason === 'tdr' || reason === 'device-removed' || reason === 'whea'
        || reason === 'gpu-temperature' || Number(current.tdrCount ?? 0) > Number(closed.snapshot.tdrCount ?? 0)
        || Number(current.wheaErrorCount ?? 0) > Number(closed.snapshot.wheaErrorCount ?? 0)
        || (typeof current.tempC === 'number' && current.tempC > abortC);
      if (fatalInGap) {
        const detail = 'A fatal hardware event followed the VRAM window; no fallback is permitted.';
        rowState(closed.index, { state: 'failed', vramMhz: closed.step, detail, causes });
        throw new Error(detail);
      }
      const restored = await failVramStep(closed.index, closed.step, closed.prior,
        reason ?? 'a late hardware event or artifact mismatch', 'failed', causes,
        causes.some((cause) => cause.kind === 'artifact'));
      if (!restored) throw new Error('the VRAM step-back to ' + closed.prior + ' MHz did not read back.');
      lastGoodVram = closed.prior;
      const failedRung = verifiedVram.lastIndexOf(closed.step);
      if (failedRung >= 0) verifiedVram.splice(failedRung, 1);
      closedVram = null;
      if (current.state === 'aborted') await restartSession();
      return true;
    };
    /**
     * A fatal TDR / device-removed event during a rung.
     *
     * Settle, then VERIFY recovery (device present, recovery worker idle,
     * TDR policy known and safe) before any write. Only a proven recovery lets
     * the caller break the ladder and re-validate the PRIOR verified tuple;
     * the failed rung is never retried and never claimed stable.
     */
    /** The failed rung's own causes, with the TDR cause kept (never dropped). */
    const tdrRowCauses = (window: Awaited<ReturnType<typeof runWindow>>): RowCause[] => {
      const causes = [...(window.causes ?? [])];
      if (!causes.some((cause) => cause.kind === 'tdr')) causes.push({ kind: 'tdr' });
      return causes;
    };
    /** A second fatal during the recovery retest still names the first one. */
    const secondFatal = (fatalDetail: string): string => {
      const salvage = tdrSalvageEvidence();
      return salvage
        ? salvage.detail + ' The recovery retest hit another fatal event: ' + fatalDetail
        : fatalDetail;
    };
    const attemptTdrSalvage = async (step: number, priorGood: number, detail: string): Promise<
      { recovered: true } | { recovered: false; reason: string }> => {
      const recovery = await awaitTdrRecovery({
        probe: () => (api.tdrRecovery ? api.tdrRecovery() : Promise.resolve(null)),
        sleep: (ms) => options.sleep(ms),
        now: () => api.now(),
        isCancelled: () => options.isCancelled(),
      });
      if (!recovery.recovered) return { recovered: false, reason: recovery.reason ?? 'recovery was not verified' };
      tdrSalvage = { failed: step, capped: priorGood, detail };
      vramStopped = true;
      vramStopReason = tdrSalvageCapNote({ failedMhz: step, cappedMhz: priorGood });
      status.limitFound = true;
      lastGoodVram = priorGood;
      return { recovered: true };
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
          const beforeWrite = await poll(sessionId ?? '');
          if (!beforeWrite) throw new Error('VRAM pre-write counter snapshot unavailable.');
          if (await checkClosedVram(beforeWrite)) { vramStopped = true; break; }
          const index = vramRowStart + offset;
          const step = vramSteps[offset];
          const priorGood = lastGoodVram;
          rowState(index, { state: 'running', vramMhz: step, detail: 'Applying VRAM ' + step + ' MHz...' });
          try {
            const delta = step - priorGood;
            if (!(delta > 0)) throw new Error('the planned VRAM rung does not increase from the last passing value.');
            await ensureVram(step, 'VRAM ' + step + ' MHz', Math.min(VRAM_TOLERANCE_MHZ, delta / 4));
          } catch (error) {
            // The setter may have CHANGED the hardware even while it reported
            // a mismatch, so the previous PROVEN value is restored AND
            // verified; a step-back that cannot be verified must not continue
            // to a save.
            const restored = await failVramStep(index, step, priorGood,
              error instanceof Error ? error.message : String(error), 'failed', [{ kind: 'other', text: (error instanceof Error ? error.message : String(error)).split(/\r?\n/, 1)[0] }]);
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          await options.sleep(VF_UNDERVOLT_SETTLE_SEC * 1000);
          let window = await runWindow(VF_UNDERVOLT_VRAM_WINDOW_SEC, 'VRAM ' + step, true, false, true, beforeWrite);
          probeByRow.set(index, window.probe);
          if (window.cancelled) { cancelled = true; break; }
          // A WebView2 process failure is a hardware/UI event for THIS rung,
          // not VRAM instability: the offscreen probe cannot see compositor
          // corruption, so its clean counters never clear a dead UI process.
          // Record it, step back, and stop the ladder (no auto-continue); the
          // final 60 s validation is the only fresh proof left.
          if (window.renderFault) {
            const fault = window.renderFault;
            const restored = await failVramStep(index, step, priorGood,
              'WebView2 ' + fault.kind + ' during the VRAM window', 'unverified',
              [...window.causes, { kind: 'render-fault', text: fault.kind }]);
            rowState(index, { renderFault: fault });
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          const faultSample = lastWindowSample();
          const faultReason = String(faultSample?.abortReason ?? '');
          const tdrInWindow = window.tdr
            || Number(faultSample?.tdrCount ?? 0) > Number(beforeWrite.tdrCount ?? 0)
            || faultReason === 'tdr' || faultReason === 'device-removed';
          const wheaInWindow = Number(faultSample?.wheaErrorCount ?? 0) > Number(beforeWrite.wheaErrorCount ?? 0)
            || faultReason === 'whea';
          const thermalInWindow = faultReason === 'gpu-temperature'
            || (window.tempC !== null && window.tempC > abortC);
          if (tdrInWindow || wheaInWindow || thermalInWindow) {
            const detail = 'Fatal hardware event during VRAM ' + step + ' MHz; no fallback validation is permitted.';
            // A TDR / device-removed event alone is the one fatal class with a
            // bounded salvage: settle, verify recovery, then re-validate the
            // PRIOR verified tuple. WHEA or thermal evidence never salvages,
            // and the failed rung is never retried.
            if (tdrInWindow && !wheaInWindow && !thermalInWindow) {
              const salvage = await attemptTdrSalvage(step, priorGood, detail);
              if (salvage.recovered) {
                rowState(index, {
                  ...window, state: 'failed', vramMhz: step, causes: tdrRowCauses(window),
                  detail: detail + ' ' + tdrSalvageCapNote({ failedMhz: step, cappedMhz: priorGood })
                    + ' Retesting the last verified tuple for ' + VF_UNDERVOLT_VALIDATION_SEC + ' s.',
                });
                break;
              }
              const unrecovered = detail + ' Recovery was not verified: ' + clause(salvage.reason) + '.';
              rowState(index, { ...window, state: 'failed', vramMhz: step, causes: tdrRowCauses(window), detail: unrecovered });
              throw new Error(unrecovered);
            }
            rowState(index, { ...window, state: 'failed', vramMhz: step, detail });
            throw new Error(detail);
          }
          if (window.hard) {
            // Classify by the VRAM evidence, exactly as the Core runner does:
            // a WHEA/driver-fault/Sysman/artifact stop during THIS step is the
            // step failing - step back one step (verified), restart the dead
            // session, and validate the kept tuple. Only a second TDR (or a
            // fatal classification) still ends the run, named by its reason.
            const action = vramFailureActionFor(window, {
              artifact: Number(lastWindowSample()?.artifactErrorCount ?? 0) - Number(beforeWrite.artifactErrorCount ?? 0),
              whea: Number(lastWindowSample()?.wheaErrorCount ?? 0) - Number(beforeWrite.wheaErrorCount ?? 0),
              tdr: Number(lastWindowSample()?.tdrCount ?? 0) - Number(beforeWrite.tdrCount ?? 0),
              threshold: Number(lastWindowSample()?.thresholdBreaches ?? 0) - Number(beforeWrite.thresholdBreaches ?? 0),
              driver: Number(lastWindowSample()?.driverFaultCount ?? 0) - Number(beforeWrite.driverFaultCount ?? 0),
            });
            const restored = await failVramStep(index, step, priorGood,
              window.fatal ?? 'a hard hardware event ended the VRAM step.', 'failed', window.causes,
              window.sharedCauses.some((cause) => cause.kind === 'artifact')
                || window.causes.some((cause) => cause.kind === 'artifact')
                || Number(lastWindowSample()?.artifactErrorCount ?? 0) > Number(beforeWrite.artifactErrorCount ?? 0));
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            if (action !== 'step-back') throw new Error(window.fatal ?? 'a hard hardware event ended the VRAM step.');
            vramStopped = true;
            if (sessionEnded || lastWindowSample()?.state === 'aborted') await restartSession();
            break;
          }
          if (sessionEnded) {
            // The host ended the SESSION inside this step's window: THIS STEP
            // failed - not "not evidence" for the whole run. Step back, prove
            // the kept value, and continue on a FRESH session so the 60 s
            // combined validation can still run.
            const restored = await failVramStep(index, step, priorGood,
              sessionEndDetail ?? window.fatal ?? 'the Stability session ended.', 'failed', [...window.causes, ...window.sharedCauses]);
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            await restartSession();
            break;
          }
          const sharedFailure = (cause: WindowCause): string | null => {
            switch (cause) {
              case 'health': return 'new hardware event or artifact mismatch in the window';
              case 'artifact-abort': return 'artifact-error: a render-integrity mismatch ended the window';
              case 'thermal': return 'the GPU exceeded the thermal limit';
              case 'thermal-missing': return 'no temperature sample was available';
              case 'threshold': return 'a threshold was breached in the window';
              case 'load': return 'the workload was not stressing the GPU';
              case 'allocation': return 'allocation: the VRAM workload did not reach its allocation target';
              default: return null;
            }
          };
          // The reach target is the ACCEPTED candidate's REQUESTED curve: a
          // VRAM row proves the same tuned V/F region the walk validated.
          let coverage = coverageVerdict({
            samples: window.samples, checks: window.artifactChecks,
            maxClockMhz: window.maxClockMhz, stress: window.stress,
            requestedRungMhz: reachRungOf(best.requested),
            probe: window.probe, requireProbeCycle: true, probeAdvisory: true,
          });
          const classifiedFailure = window.allocationFailed
            ? sharedFailure('allocation') : sharedFailure(window.sharedCause);
          if (classifiedFailure) {
            rowState(index, { ...window });
            const causes: RowCause[] = window.fatal ? [...window.causes] : [...window.sharedCauses];
            if (!window.fatal && window.allocationFailed && !causes.some((cause) => cause.kind === 'allocation-incomplete')) causes.push({ kind: 'allocation-incomplete' });
            if (!window.fatal) causes.push(...coverage.causes.filter((cause) => !causes.some((existing) => existing.kind === cause.kind && existing.text === cause.text)));
            if (!causes.length) causes.push({ kind: 'other' });
            const secondary = !window.fatal && window.allocationFailed ? sharedFailure(window.sharedCause) : null;
            const reason = (window.fatal ?? classifiedFailure) + (secondary && secondary !== classifiedFailure ? '. ' + secondary : '')
              + (!window.fatal && causes.some((cause) => cause.kind === 'threshold') && secondary !== sharedFailure('threshold') && classifiedFailure !== sharedFailure('threshold') ? '. ' + sharedFailure('threshold') : '')
              + (!window.fatal && !coverage.ok ? '. ' + coverage.blocking : '');
            const restored = await failVramStep(index, step, priorGood, reason, 'failed', causes,
              causes.some((cause) => cause.kind === 'artifact'));
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          if (!window.fatal && !coverage.ok && canRetest()) {
            // The same one-retest rule the candidate rows use: a window with no
            // check / no load is retested once before it is rejected.
            retestsUsed += 1;
            const retestRow = status.rows.length;
            status.rows.push({
              id: 'vram-retest-' + retestRow, kind: 'validation', offset: null, vramMhz: step,
              label: 'Retest ' + VF_UNDERVOLT_VRAM_WINDOW_SEC + ' s · coverage · VRAM ' + step + ' MHz', state: 'running', detail: '',
              meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
              voltageDeltaMv: null, tempC: null, vramTempC: null, observedVramMhz: null, vramDeltaMhz: null, samples: 0,
              artifactChecks: 0, unverified: false, curve: null,
            });
            emit();
            const retest = await runWindow(VF_UNDERVOLT_VRAM_WINDOW_SEC, 'VRAM coverage retest', true, false, true);
            if (retest.renderFault) {
              // Same rule as the rung window: a WebView2 process failure in the
              // retest is a hardware/UI event, never a passing retest.
              const fault = retest.renderFault;
              const restored = await failVramStep(index, step, priorGood,
                'WebView2 ' + fault.kind + ' during the VRAM coverage retest', 'unverified',
                [...retest.causes, { kind: 'render-fault', text: fault.kind }]);
              status.rows[retestRow] = {
                ...status.rows[retestRow], ...retest, probeEvidence: retest.probe,
                state: 'unverified', unverified: true, renderFault: fault,
                detail: 'The VRAM coverage retest was refused: WebView2 ' + fault.kind
                  + ' during the window; the rung is not proven.',
              };
              emit();
              vramStopped = true;
              if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
              break;
            }
            const retestCoverage = coverageVerdict({
              samples: retest.samples, checks: retest.artifactChecks,
              maxClockMhz: retest.maxClockMhz, stress: retest.stress,
              requestedRungMhz: reachRungOf(best.requested),
              probe: retest.probe, requireProbeCycle: true, probeAdvisory: true,
            });
            const retestFailure = retest.allocationFailed
              ? sharedFailure('allocation') : sharedFailure(retest.sharedCause);
            const retestOk = !retest.fatal && !retest.cancelled && !retestFailure && retestCoverage.ok;
            status.rows[retestRow] = {
              ...status.rows[retestRow], ...retest, probeEvidence: retest.probe, causes: retest.fatal ? retest.causes : [...retest.sharedCauses, ...(retest.allocationFailed && !retest.sharedCauses.some((cause) => cause.kind === 'allocation-incomplete') ? [{ kind: 'allocation-incomplete' as const }] : []), ...retestCoverage.causes.filter((cause) => !retest.sharedCauses.some((shared) => shared.kind === cause.kind && shared.text === cause.text)), ...(retestFailure && !retest.sharedCauses.length && !retest.allocationFailed ? [{ kind: 'other' as const, text: retestFailure }] : [])], vramMhz: step,
              state: retestOk ? 'passed' : retest.fatal || retestFailure ? 'failed' : 'unverified',
              unverified: !retestOk && !retest.fatal && !retestFailure,
              detail: retest.fatal ? retest.fatal : retestFailure ? retestFailure
                + (retest.allocationFailed && sharedFailure(retest.sharedCause) && sharedFailure(retest.sharedCause) !== retestFailure ? '. ' + sharedFailure(retest.sharedCause) : '')
                + (retest.sharedCauses.some((cause) => cause.kind === 'threshold') && retest.sharedCause !== 'threshold' ? '. ' + sharedFailure('threshold') : '')
                + (retestCoverage.ok ? '' : '. ' + retestCoverage.blocking)
                : retestCoverage.ok
                  ? 'The coverage retest proved VRAM ' + step + ' MHz ('
                    + evidenceCopy(retest.artifactChecks, retest.stress) + ').'
                  : 'The ' + VF_UNDERVOLT_VRAM_WINDOW_SEC + ' s retest still lacks evidence: ' + retestCoverage.blocking,
            };
            emit();
            if (retest.cancelled) { cancelled = true; break; }
            if (retest.tdr || retest.sharedCause === 'thermal'
              || [...retest.causes, ...retest.sharedCauses].some((cause) => cause.kind === 'whea')) {
              throw new Error(retest.fatal ?? 'A fatal hardware event ended the VRAM retest.');
            }
            if (retest.hard) {
              const action = vramFailureActionFor(retest);
              if (action !== 'step-back') throw new Error(retest.fatal ?? 'a hard hardware event ended the VRAM coverage retest.');
              const restored = await failVramStep(index, step, priorGood,
                retest.fatal ?? 'a hard hardware event ended the VRAM coverage retest.', 'failed', retest.causes);
              vramStopped = true;
              if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
              if (sessionEnded || lastWindowSample()?.state === 'aborted') await restartSession();
              break;
            }
            if (sessionEnded) {
              const restored = await failVramStep(index, step, priorGood,
                sessionEndDetail ?? retest.fatal ?? 'the Stability session ended.', 'failed', retest.causes);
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
              window.fatal ? 'failed' : 'unverified', window.fatal ? window.causes : coverage.causes);
            vramStopped = true;
            if (!restored) throw new Error('the VRAM step-back to ' + priorGood + ' MHz did not read back.');
            break;
          }
          // Only a PROVEN step becomes the tuple's VRAM value.
          lastGoodVram = step;
          verifiedVram.push(step);
          closedVram = lastWindow ? { index, step, prior: priorGood, snapshot: lastWindow } : null;
          rowState(index, { ...window, state: 'passed', vramMhz: step, probeEvidence: window.probe,
            detail: 'VRAM ' + step + ' MHz held the ' + VF_UNDERVOLT_VRAM_WINDOW_SEC + ' s window ('
              + evidenceCopy(window.artifactChecks, window.stress) + ').' });
        }
        if (!vramStopped && await checkClosedVram()) vramStopped = true;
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

    if (tdrSalvageEvidence()) {
      // A TDR, not the walk bound, ended this run: never report the bound.
      status.boundReached = false;
      status.limitFound = true;
      status.winnerNote = [status.winnerNote, tdrSalvageCapNote({
        failedMhz: tdrSalvageEvidence()!.failed, cappedMhz: tdrSalvageEvidence()!.capped,
      })].filter((note): note is string => !!note).join(' ');
    }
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
    // Only earlier VRAM rungs proven during this run are eligible for a
    // soft validation retry; preserve the accepted curve and scalar axes.
    addTuple(best.curve, baseVram, best);
    for (let index = verifiedVram.length - 1; index >= 0; index -= 1) {
      const previous = verifiedVram[index];
      if (previous < baseVram) addTuple(best.curve, previous, best);
    }
    // With no VRAM sweep, retain the existing VF-only validation behavior.
    if (vramSteps.length === 0) {
      const prior = passing.length > 1 ? passing[passing.length - 2] : null;
      const stockBest: Best = { curve: stock, requested: stock, mean: obs0, deltaMv: 0, measured: false, targetMv: 0 };
      if (prior) addTuple(prior.curve, baseVram, prior);
      if (best.deltaMv !== 0) addTuple(stockBest.curve, baseVram, stockBest);
    }
    // After a TDR salvage ONLY the prior verified tuple is retested: a failure
    // must abort with the fatal reason, never step down the ladder.
    const tupleList = tdrSalvageEvidence() ? tuples.slice(0, 1) : tuples.slice(0, 4);
    let validationIndex = vramRowStart + vramSteps.length;
    /** A validation window's hard flag is not automatically fatal: a soft
     *  reason (WHEA/driver-fault/Sysman/artifact) fails THIS tuple and steps
     *  down the escalation ladder. A TDR advances the same ladder; only
     *  the ladder's exhaustion (or a fatal classification) ends the run. */
    const validationFailureAction = (w: Awaited<ReturnType<typeof runWindow>>): ReturnType<typeof classifyVramFailure> =>
      vramFailureActionFor(w);
    let validated: { curve: VfCurvePoint[]; vram: number; best: Best } | null = null;
    let lastFailure = '';
    for (let attempt = 0; attempt < tupleList.length; attempt += 1) {
      const tuple = tupleList[attempt];
      let vfApplyNote = '';
      if (attempt > 0) {
        status.rows.push({
          id: 'validation-' + (attempt + 1), kind: 'validation', offset: null, vramMhz: tuple.vram,
          label: 'Validation 60 s', state: 'pending', detail: '', meanClockMhz: null,
          maxClockMhz: null, spreadMhz: null, measuredVoltageV: null, voltageDeltaMv: null,
          tempC: null, vramTempC: null, observedVramMhz: null, vramDeltaMhz: null, samples: 0, artifactChecks: 0, unverified: false, curve: null,
        });
        validationIndex = status.rows.length - 1;
      }
      rowState(validationIndex, {
        state: 'running', vramMhz: tuple.vram, curve: tuple.curve,
        voltageDeltaMv: tuple.best.deltaMv,
        ...(tdrSalvageEvidence() && attempt === 0
          ? { label: 'Retest 60 s · recovery · VRAM ' + tuple.vram + ' MHz' } : {}),
        detail: (tdrSalvageEvidence() && attempt === 0 ? 'Recovery retest 60 s on ' : 'Validation 60 s on ')
          + tuple.vram + ' MHz VRAM...',
      });
      const live = await api.readCurve().catch(() => null);
      // The validation tuple may already be live after the UV walk/VRAM
      // step-back. Re-writing it would be a voltage-only/normalized write;
      // skip the curve write and validate the tuple as-is.
      const applied = live && alreadyLiveCurve(live, tuple.curve)
        ? {
          curve: live, ignored: false, activationVerdict: null, topDeltaMhz: null,
          maxFrequencyDeltaMhz: null, driverAdjusted: false, message: null,
        }
        : await applyCurve(tuple.curve, live ?? capture.live, 'validation');
      if (!applied || fatal) {
        rowState(validationIndex, { state: 'failed', detail: fatal ?? 'the curve was not applied.' });
        throw new Error(fatal ?? 'curve apply failed');
      }
      let effective = applied.curve;
      if (applied.ignored && !alreadyLiveCurve(applied.curve, tuple.curve)) {
        // A no-op that left a DIVERGENT curve live is a VF-APPLY state, not
        // VRAM instability: re-read after a short settle, then retry the apply
        // once. Classify what the driver holds instead of consuming the VRAM
        // ladder (the old `continue` stepped down a VRAM rung for a curve
        // state that rung never caused).
        await options.sleep(250);
        let settled = await api.readCurve().catch(() => null);
        let applyState = vfApplyStateOf(settled, tuple.curve);
        if (applyState === 'divergent-no-response') {
          const retried = await applyCurve(tuple.curve, settled ?? capture.live, 'validation retry');
          if (retried && !fatal) {
            await options.sleep(250);
            settled = retried.curve;
            applyState = vfApplyStateOf(settled, tuple.curve);
          }
        }
        if ((applyState === 'normalized-lower' || applyState === 'already-live') && settled) {
          // The driver holds its own normalized/downward solution (or has
          // settled onto the request). Keep it as the effective curve and let
          // the clock-hold test judge it.
          effective = settled;
          vfApplyNote = ' The driver holds a normalized/lower solution'
            + ' (top ' + Math.round(Math.max(...settled.map((point) => point.freqMhz))
              - Math.max(...tuple.curve.map((point) => point.freqMhz))) + ' MHz vs the request); validated it.';
        } else {
          const topOf = (curve: VfCurvePoint[]): number => Math.max(...curve.map((point) => point.freqMhz));
          const topDelta = settled ? topOf(settled) - topOf(tuple.curve) : null;
          const detail = 'Validation 60 s on ' + tuple.vram + ' MHz VRAM did not run: '
            + 'VF-apply state divergent/no response after one retry'
            + (topDelta === null ? ' (the live curve is unreadable)'
              : ' (top ' + (topDelta > 0 ? '+' : '') + topDelta + ' MHz vs the request)')
            + '. The VRAM ladder is not consumed for a VF-apply state.';
          rowState(validationIndex, {
            state: 'unverified', detail, curve: settled, unverified: true,
            causes: [{ kind: 'driver-fault', text: applyState }],
          });
          lastFailure = detail;
          throw new Error(detail);
        }
      }
      // Verify what the driver ACTUALLY holds, not what this run last booked:
      // a failed earlier tuple may have left the clock elsewhere.
      try { await ensureVram(tuple.vram, 'the validation VRAM write'); } catch (error) {
        rowState(validationIndex, { state: 'failed', detail: error instanceof Error ? error.message : String(error) });
        throw new Error(error instanceof Error ? error.message : 'the validation VRAM write failed.');
      }
      let window = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'validation', true, true);
      let windowTerminal = hostTerminalOf(lastWindow);
      if (window.renderFault) {
        // The UI process died during the final validation. Counters cannot
        // clear it and the offscreen probe cannot see the compositor, so the
        // result is refused (never saved) and the fault is recorded.
        const fault = window.renderFault;
        rowState(validationIndex, {
          ...window, state: 'unverified', unverified: true, renderFault: fault,
          probeEvidence: window.probe, hostTerminal: windowTerminal,
          causes: [...window.causes, { kind: 'render-fault', text: fault.kind }],
          detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM refused: WebView2 '
            + fault.kind + ' during the window; the result is not saved.',
        });
        throw new Error('WebView2 ' + fault.kind + ' during the final validation; result refused.');
      }
      if (window.tdr || window.sharedCause === 'thermal'
        || [...window.causes, ...window.sharedCauses].some((cause) => cause.kind === 'whea')) {
        const detail = secondFatal(window.fatal ?? 'A fatal hardware event ended combined validation.');
        rowState(validationIndex, { ...window, state: 'failed', detail, hostTerminal: windowTerminal });
        throw new Error(detail);
      }
      if (window.hard) {
        consecutiveFailures += 1;
        if (validationFailureAction(window) !== 'step-back') throw new Error(window.fatal ?? 'a hard hardware event ended the validation.');
        rowState(validationIndex, { ...window, state: 'failed', causes: window.causes,
          detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
            + clause(window.fatal ?? 'a hard hardware event ended the validation.')
            + ' Stepping down to the next tuple.', hostTerminal: windowTerminal });
        lastFailure = window.fatal ?? 'a hard hardware event ended the validation.';
        if (sessionEnded || lastWindowSample()?.state === 'aborted') await restartSession();
        continue;
      }
      if (sessionEnded) {
        consecutiveFailures += 1;
        // The host ended the SESSION inside this validation window: this TUPLE
        // is not verified. Name it, start a FRESH session and step down to the
        // next tuple - never a raw abort, never a saved tuple.
        rowState(validationIndex, { ...window, state: 'failed',
          detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
            + clause(sessionEndDetail ?? window.fatal ?? 'the Stability session ended.')
            + ' Stepping down to the next tuple.', hostTerminal: windowTerminal });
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
        probe: window.probe, requireProbeCycle: true,
      });
      let retestReport: { causes: RowCause[]; detail: string } | null = null;
      if (!window.fatal && !window.cancelled && holds && !coverage.ok && canRetest()) {
        // The same one-retest rule on the FINAL validation: a 60 s window that
        // recorded no check is retested once
        // on the same tuple before the tuple is rejected.
        retestsUsed += 1;
        rowState(validationIndex, {
          state: 'running', vramMhz: tuple.vram, curve: tuple.curve,
          detail: 'Validation 60 s: coverage retest on the same tuple...',
        });
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'validation coverage retest', true, true);
        const retestTerminal = hostTerminalOf(lastWindow);
        if (retest.renderFault) {
          // The UI process died during the coverage retest. The retest must
          // never be adopted as a pass: record it, refuse the result.
          const fault = retest.renderFault;
          rowState(validationIndex, {
            ...retest, state: 'unverified', unverified: true, renderFault: fault,
            probeEvidence: retest.probe, hostTerminal: retestTerminal,
            causes: [...retest.causes, { kind: 'render-fault', text: fault.kind }],
            detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM refused: WebView2 '
              + fault.kind + ' during the coverage retest; the result is not saved.',
          });
          throw new Error('WebView2 ' + fault.kind + ' during the validation coverage retest; result refused.');
        }
        if (retest.tdr || retest.sharedCause === 'thermal'
          || [...retest.causes, ...retest.sharedCauses].some((cause) => cause.kind === 'whea')) {
          const detail = secondFatal(retest.fatal ?? 'A fatal hardware event ended the validation retest.');
          rowState(validationIndex, { ...retest, state: 'failed', detail, hostTerminal: retestTerminal });
          throw new Error(detail);
        }
        if (retest.hard) {
          consecutiveFailures += 1;
          if (validationFailureAction(retest) !== 'step-back') {
            rowState(validationIndex, { ...retest, state: 'failed', detail: retest.fatal ?? 'a hard hardware event ended the validation retest.', hostTerminal: retestTerminal });
            throw new Error(retest.fatal ?? 'a hard hardware event ended the validation retest.');
          }
          rowState(validationIndex, { ...retest, state: 'failed', causes: retest.causes,
            detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
              + clause(retest.fatal ?? 'a hard hardware event ended the validation retest.')
              + ' Stepping down to the next tuple.', hostTerminal: retestTerminal });
          lastFailure = retest.fatal ?? 'a hard hardware event ended the validation retest.';
          if (sessionEnded || lastWindowSample()?.state === 'aborted') await restartSession();
          continue;
        }
        if (sessionEnded) {
          consecutiveFailures += 1;
          rowState(validationIndex, { ...retest, state: 'failed',
            detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM failed: '
              + clause(sessionEndDetail ?? retest.fatal ?? 'the Stability session ended.')
              + ' Stepping down to the next tuple.', hostTerminal: retestTerminal });
          lastFailure = sessionEndDetail ?? retest.fatal ?? 'the Stability session ended during the validation retest';
          await restartSession();
          continue;
        }
        const retestHolds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const retestCoverage = coverageVerdict({
          samples: retest.samples, checks: retest.artifactChecks,
          maxClockMhz: retest.maxClockMhz, stress: retest.stress,
          requestedRungMhz: reachRungOf(tuple.best.requested),
          probe: retest.probe, requireProbeCycle: true,
        });
        if (!retest.cancelled && (retest.fatal || (retestHolds && retestCoverage.ok))) {
          window = retest;
          windowTerminal = retestTerminal;
          holds = retestHolds;
          coverage = retestCoverage;
        } else if (!retest.cancelled && !retest.fatal) {
          // Keep the original verdict inputs, but do not discard independent
          // observations from an unsuccessful coverage retest.
          retestReport = {
            causes: [...(!retestHolds ? [{ kind: 'clock-loss' as const }] : []), ...retestCoverage.causes],
            detail: (retestHolds ? 'The validation coverage retest held the stock clock.'
              : 'Lost the stock clock during the validation coverage retest.')
              + (retestCoverage.ok ? '' : ' ' + retestCoverage.blocking)
              + ' · retest sweep evidence: ' + retest.windowEvidence.sweep
              + (retest.windowEvidence.reach ? ' · ' + retest.windowEvidence.reach : ''),
          };
        }
      }
      const ok = !window.fatal && !window.cancelled && holds && coverage.ok;
      rowState(validationIndex, {
        ...window, probeEvidence: window.probe,
        causes: window.fatal ? window.causes : [...(!holds ? [{ kind: 'clock-loss' as const }] : []), ...coverage.causes, ...(retestReport?.causes.filter((cause) => !coverage.causes.some((initial) => initial.kind === cause.kind && initial.text === cause.text)) ?? [])], state: ok ? 'passed' : window.fatal || !holds ? 'failed' : 'unverified',
        hostTerminal: windowTerminal,
        unverified: !ok && !window.fatal && holds,
        curve: effective, vramMhz: tuple.vram,
        voltageDeltaMv: tuple.best.deltaMv,
        measuredVoltageV: tuple.best.measured ? window.measuredVoltageV : null,
        detail: window.fatal ? window.fatal
          : (!holds ? 'Lost the stock clock during validation.' + (coverage.ok ? '' : ' ' + coverage.blocking)
            : !coverage.ok ? 'Validation is not verified: ' + coverage.blocking
              : 'Validation held the clock (' + evidenceCopy(window.artifactChecks, window.stress) + ').'
                + laneNote() + vfApplyNote) + (retestReport ? ' ' + retestReport.detail : ''),
      });
      if (window.cancelled) { cancelled = true; throw new Error('cancelled'); }
      if (window.hard && validationFailureAction(window) !== 'step-back') throw new Error(window.fatal ?? 'a hard hardware event ended the validation.');
      if (ok) {
        lastGoodVram = tuple.vram;
        validated = { curve: effective, vram: tuple.vram, best: tuple.best };
        // The final validation is the fresh proof a demoted rung needed.
        if (demotedRungs.has(tuple.vram)) {
          demotedRungs.delete(tuple.vram);
          for (let row = 0; row < status.rows.length; row += 1) {
            const candidate = status.rows[row];
            if (candidate.kind === 'vram' && candidate.vramMhz !== null
              && Math.abs(candidate.vramMhz - tuple.vram) < 0.5 && candidate.state === 'unverified') {
              // rowState (not a bare field write) so the demotion's artifact
              // causes are cleared with the stale state, not left behind.
              rowState(row, {
                state: 'passed', unverified: false,
                detail: candidate.detail + ' Re-proven by the final 60 s validation.',
              });
              break;
            }
          }
        }
        break;
      }
      consecutiveFailures += 1;
      lastFailure = window.fatal
        ?? (!holds ? (window.meanClockMhz === null ? 'the tuple clock hold could not be verified'
          : 'the tuple did not hold the stock clock within the baseline noise band')
          + (coverage.ok ? '' : '. ' + coverage.blocking)
          : coverage.blocking ?? 'the validation was not verified');
    }
    if (!validated) {
      const salvage = tdrSalvageEvidence();
      throw new Error(salvage
        ? salvage.detail + ' The recovery retest at the last verified tuple did not pass'
          + (lastFailure ? ': ' + lastFailure : '.')
        : 'No tuning tuple held 60 s' + (lastFailure ? ': ' + lastFailure : '.'));
    }

    const live = await api.readCurve().catch(() => null);
    if (!live || !vfRestoreMatches(live, validated.curve)) {
      throw new Error('the validated curve did not read back before save.');
    }
    // The combined tuple includes the VRAM clock: the driver must still HOLD
    // the value this run validated. A curve read-back alone never proves it,
    // and a VF-only host (or an unreadable VRAM surface) is never asked for a
    // fabricated 0 MHz read-back.
    if (vramTracked) {
      const liveVram = api.readVram ? await boundedVram(api.readVram(), 'validated VRAM read-back').catch((error) => {
        if (vramOperationUncertain) throw error;
        return null;
      }) : null;
      if (!vramMatches(liveVram, validated.vram)) {
        throw new Error('the validated VRAM clock did not read back before save (expected '
          + validated.vram + ' MHz, the driver reports '
          + (liveVram === null ? 'nothing' : liveVram + ' MHz') + ').');
      }
    }
    // Result-describing fields derive from the VALIDATED tuple, never from a
    // save: a deferred run records them (with resultReady) instead of saving.
    // The voltage claim derives from the curve that actually ran: an adopted
    // re-solve may carry different voltages than the candidate that won the
    // walk, and its delta must not be borrowed.
    const savedDerivedDeltaMv = vfDerivedVoltageDeltaMv(stock, validated.curve, validated.best.mean);
    const claimDeltaMv = savedDerivedDeltaMv ?? validated.best.deltaMv;
    const recordResult = (): void => {
      status.winner = validated.curve;
      status.winnerMeanMhz = validated.best.mean;
      status.voltageDeltaMv = claimDeltaMv;
      status.voltageMeasured = savedDerivedDeltaMv !== null && savedDerivedDeltaMv === validated.best.deltaMv
        ? validated.best.measured : false;
      // A stock fallback has no voltage reduction to claim: name the stock
      // clock and the VRAM calibrated with it, never "@ +0 mV".
      // A non-positive saved delta is no reduction at all (the saved curve
      // sits at/above stock at the mean clock): make no voltage claim, while
      // status.voltageDeltaMv above stays faithful to the saved curve.
      status.claim = tuningFinishedUndervolt(
        vramExcluded ? null : validated.vram, claimDeltaMv <= 0 ? null : claimDeltaMv,
      ) + (tdrSalvageEvidence() ? ' · recovered, capped at ' + tdrSalvageEvidence()!.capped + ' MHz' : '');
      // The TDR cap note is already on winnerNote; do not repeat it.
      if (vramStopReason && !tdrSalvageEvidence()) {
        status.winnerNote = [status.winnerNote, vramStopReason].filter((note): note is string => !!note).join(' ');
      }
      if (vramPlan.note) {
        status.winnerNote = [status.winnerNote, vramPlan.note].filter((note): note is string => !!note).join(' ');
      }
      if (vramExcluded) {
        status.winnerNote = [status.winnerNote, 'VRAM overclock excluded; VRAM left unchanged.']
          .filter((note): note is string => !!note).join(' ');
      }
    };
    if (deferred) {
      // No save and no journal clear: the fly-in owns the commit, and the
      // journal stays on disk until it commits or a verified restore runs.
      recordResult();
      status.winnerVramMhz = vramExcluded ? null : vramTracked ? validated.vram : capture.vramMhz ?? null;
      status.vramIncluded = !vramExcluded;
      status.vramTracked = vramTracked;
      status.vramStepMhz = vramStep;
      status.vramFloorMhz = vramStock;
      status.stepBackCurve = stepBackCurveFor(validated.best);
      status.winnerTargetMv = validated.best.targetMv;
      status.resultReady = true;
      status.profileSaved = false;
      status.profileActivated = false;
      status.activationStatus = null;
      status.activationMessage = null;
      status.message = 'Tuning validated: the tuned curve is live but not saved. '
        + 'Review the result to apply or discard it.'
        + (tdrSalvageEvidence() ? ' ' + tdrSalvageCapNote({ failedMhz: tdrSalvageEvidence()!.failed, cappedMhz: tdrSalvageEvidence()!.capped }) : '');
      status.phase = 'completed';
      status.rows = status.rows.filter((row) => row.state !== 'pending');
      keptLive = true;
      emit();
    } else {
      const save = await api.saveProfile({
        curve: validated.curve,
        powerLimitW: capture.powerLimitW,
        // Excluded VRAM omits the value entirely (mirrors Core): the profile
        // schema field is optional, so activation never re-applies the same
        // VRAM clock as if it had been tuned. Other untracked surfaces save
        // the untouched current value only.
        vramMhz: vramExcluded ? null : vramTracked ? validated.vram : capture.vramMhz ?? null,
      });
      status.profileSaved = save.saved;
      status.profileActivated = save.activated;
      status.activationStatus = save.status;
      status.activationMessage = save.message ?? null;
      if (!save.saved || !save.activated) throw new Error(save.message ?? 'the Undervolt profile was not activated.');
      // The journal gates boot recovery: a pending entry is read as an
      // interrupted run (the pre-sweep tuple is restored and the boot profile
      // apply is skipped). Retry the clear once, then never report a clean
      // success: the tuple stays applied, but cleanup pending is surfaced.
      try {
        await api.clearJournal();
        status.journalCleared = true;
      } catch {
        try {
          await api.clearJournal();
          status.journalCleared = true;
        } catch {
          status.journalCleared = false;
          status.cleanupPending = true;
        }
      }
      applied = true;
      recordResult();
      status.message = status.cleanupPending
        ? status.claim + ' Cleanup pending: the recovery journal is still set, so the next boot may restore the pre-sweep settings.'
        : status.claim;
      status.phase = 'completed';
      status.rows = status.rows.filter((row) => row.state !== 'pending');
      keptLive = applied;
      emit();
    }
  } catch (error) {
    if (!fatal) fatal = error instanceof Error ? error.message : String(error);
    if (status.activeIndex >= 0 && status.rows[status.activeIndex]?.state === 'running') {
      rowState(status.activeIndex, { state: 'failed', detail: fatal });
    }
    if (fatal === 'cancelled' || options.isCancelled()) cancelled = true;
    status.fatal = cancelled ? null : fatal;
    status.phase = cancelled ? 'cancelled' : 'failed';
    status.message = cancelled ? 'Cancelled; restoring the pre-sweep settings...' : fatal;
  } finally {
    if (sessionId) { try { await api.cancelSession(sessionId); } catch { /* already final */ } }
    if (!keptLive && !vramOperationUncertain) {
      status.phase = 'restoring';
      status.message = 'Restoring the pre-sweep settings...';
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
        if (status.restored && !status.cleanupPending) {
          try { await api.clearJournal(); status.journalCleared = true; } catch { status.journalCleared = false; }
        }
        try { await api.restoreMode(); } catch { /* best effort */ }
        // A cleanup-pending first failure is NEVER masked by (or allowed to
        // mask) the restore verdict: an unverified restore is appended on
        // its own line to both the fatal text and the failed row detail.
        const appendRestoreNotVerified = (): void => {
          if (!status.cleanupPending || !status.fatal || status.fatal.includes('Stock restore not verified.')) return;
          const original = status.fatal;
          status.fatal = original + '\nStock restore not verified.';
          for (const row of status.rows) {
            if (row.detail === original) row.detail += '\nStock restore not verified.';
          }
        };
        if (!curveOk) {
          if (status.cleanupPending && status.fatal) appendRestoreNotVerified();
          else {
            status.fatal = status.fatal ?? restoreError
              ?? 'the VF curve did not read back as the captured stock curve.';
          }
        }
        if (!status.restored) {
          if (status.cleanupPending && status.fatal) appendRestoreNotVerified();
          else status.fatal = status.fatal ?? 'the pre-sweep tuple could not be verified as restored.';
        }
      }
    }
    if (!keptLive) {
      status.phase = status.restored
        ? (cancelled ? 'cancelled' : 'failed')
        : 'failed';
      if (cancelled) {
        status.message = status.restored
          ? 'Cancelled; the pre-sweep settings were restored.'
          : 'Cancelled; the pre-sweep settings could not be verified as restored - use Reset in the recovery card.';
      }
      else if (!status.message || status.message === 'Restoring the pre-sweep settings...') {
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
