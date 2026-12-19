// Auto Tuning runner (DOM-free orchestration).
//
// The modal supplies the native calls; this module owns the stage sequence
// (PL -> voltage -> core -> VRAM), the journal-before-apply rule, per-stage
// step-back, the 20 s step windows, the 60 s final core validation with
// bounded step-down, the 8 s VRAM steps on the same continuous session as the
// final validation, and the success/failure finalization (success keeps the
// tuned result applied and activates the profile; failure restores the
// pre-sweep tuple).
//
// Stage plan values are DISPLAY units (W, V, MHz). AutoOcRunApi.applyControl
// takes those values and converts them to the raw settings payload itself.

import {
  AUTO_OC_FINAL_VALIDATION_SEC, AUTO_OC_FINAL_VALIDATION_STEP_DOWNS, AUTO_OC_PL_VOLT_SOAK_SEC, AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC,
  AUTO_OC_VRAM_SETTLE_SEC, AUTO_OC_VRAM_SOAK_SEC,
  autoOcStressEvidence, classifyAutoOcSoak, formatStageValue, isAutoOcAbortOutcome, isAutoOcSlowWindowOutcome, wheaCoverageWarning, normalizeWheaRecords,
  isAutoOcSoftStepOutcome, isAutoOcRecoverableTdrOutcome, classifyVramFailure, planEscalationLadder,
  hostVerdictOf, hostClassOf, hostVerdictNote, hostVerdictReasons, hostNoteBody,
  AUTO_OC_TDR_RECOVERY_LAST_VERIFIED_DETAIL, AUTO_OC_TDR_RECOVERY_PRESWEEP_DETAIL, AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL,
  renderFaultEvidence, vramSessionSeconds, vramValidationAttempts, vramValidationSessionSeconds,
  type AutoOcRenderFault, type AutoOcSoakOutcome, type AutoOcSoakStatus, type AutoOcStageName, type AutoOcStagePlan,
  type AutoOcStagedPlan, type AutoOcStressEvidence, type HostVerdictClass,
} from './pure/auto-oc.ts';
import { revertSuffix, stabilityRevertFields, type StabilityRevert } from './pure/stability-outcome.ts';
import { STABILITY_TEST_NAME } from './pure/stability-copy.ts';
import type { StabilityLoadProfile, StabilityTdrPolicy } from './types.ts';
import {
  buildWindowInput, classifyWindow, hostRowCauses, hostRowNote, dedupeRowCauses,
  type WindowInputContext, type RowCause,
} from './pure/window-verdict.ts';
import { tuningFinishedCore } from './pure/auto-tuning-copy.ts';

export function buildAutoOcWindowInput(before: AutoOcSoakStatus | null | undefined, after: AutoOcSoakStatus | null | undefined, context: WindowInputContext) {
  const counters = (sample: AutoOcSoakStatus | null | undefined) => ({
    samples: sample?.sampleCount, checks: sample?.artifactChecks, artifactErrors: sample?.artifactErrorCount,
    tdr: sample?.tdrCount, whea: sample?.whea?.errorCount, thresholds: sample?.thresholdBreaches,
  });
  return buildWindowInput(counters(before), counters(after), context);
}
import {
  vramNoStepHeadline, vramRowDetail, vramSessionEndedMessage,
  vramStepBackHeadline, type VramStepBackCause,
} from './pure/vram-copy.ts';

/**
 * Whether an Auto Tuning soak is a genuine VALIDATION run.
 *
 * Only a gate the host itself assessed as safe, with nothing overridden and no
 * pending reboot, qualifies. A "Proceed anyway" acceptance, an unknown verdict
 * (dev host) and an unsafe verdict all leave it false: the run still soaks, but
 * it must never claim validation evidence.
 */
export function autoOcValidationRun(
  override: { verdict: StabilityTdrPolicy | null; at: number; mode: 'core' | 'vf' } | null | undefined,
  lastVerdict: StabilityTdrPolicy | null | undefined,
): boolean {
  if (override) return false;
  return lastVerdict?.state === 'safe' && lastVerdict.rebootPending !== true;
}

/**
 * Append the host's settled recovery outcome ONCE, at terminal-message
 * assembly, for requests that opted into host recovery. 'none' leaves the
 * runner-owned message untouched.
 */
/** How long an opted-in terminal path waits for the host to settle recovery. */
export const AUTO_OC_RECOVERY_SETTLE_MS = 5000;

export interface AutoOcRecoveryPollApi {
  pollSoak(runId: string): Promise<(AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null>;
  now(): number;
  sleep(ms: number): Promise<void>;
}

/**
 * Collect the SETTLED recovery result for an opted-in run.
 *
 * `onAbort:'none'` returns the seed untouched (the runner owns recovery).
 * A terminal whose revert is still `pending` is polled until the host settles
 * it (or the deadline passes); a cancellation passes `seed:null` and reads the
 * host's post-cancel result. This never invents a revert: an absent/unavailable
 * result stays absent.
 */
export async function settleAutoOcRecovery(
  runId: string,
  seed: (AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null | undefined,
  api: AutoOcRecoveryPollApi,
  onAbort: 'none' | 'restore-lkg' | 'reset-default' | undefined,
  pollMs: number,
  timeoutMs = AUTO_OC_RECOVERY_SETTLE_MS,
): Promise<(AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null> {
  if (!onAbort || onAbort === 'none') return seed ?? null;
  // A terminal with explicit settled recovery is already final.
  const settled = (status: (AutoOcSoakStatus & { state?: string }) | null | undefined): boolean =>
    !!status && status.state !== 'running' && status.revertState !== undefined
    && status.revertState !== null && status.revertState !== 'pending';
  if (settled(seed)) return seed ?? null;
  // Keep the strongest evidence seen: a cancellation/seed may be missing while
  // the host still reports running, then pending, then a confirmed result.
  let evidence = seed ?? null;
  let terminal: (AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null = null;
  const deadline = api.now() + timeoutMs;
  while (api.now() < deadline) {
    await api.sleep(pollMs);
    let polled = null;
    try {
      polled = await api.pollSoak(runId);
    } catch {
      polled = null;
    }
    // null and late 'running' replies are NOT terminal: keep polling.
    if (!polled) continue;
    if (polled.state !== 'running') terminal = polled;
    if (polled.revertState === 'pending' || settled(polled)) evidence = polled;
    if (settled(polled)) return polled;
  }
  // No settled confirmation: return the last real evidence (never a bare
  // running snapshot), or a terminal without a revert if that is all there is.
  return evidence ?? terminal ?? seed ?? null;
}

/** The host's reported recovery, named only as far as the reply supports. */
export function autoOcRevertLabel(revert: StabilityRevert | null | undefined): string | null {
  if (!revert) return null;
  if (revert.revertState === 'failed') {
    const text = revertSuffix(revert).trim();
    return text || 'host revert FAILED';
  }
  if (revert.reverted === true || revert.revertState === 'reverted') {
    return revertSuffix(revert).trim() || 'host reverted';
  }
  if (revert.revertState === 'pending') return 'host revert pending';
  return null;
}

export function appendAutoOcRecovery(
  message: string,
  onAbort: 'none' | 'restore-lkg' | 'reset-default' | undefined,
  revert: StabilityRevert | null | undefined,
): string {
  if (!onAbort || onAbort === 'none') return message;
  return message + revertSuffix(revert);
}

export type AutoOcPhase = 'idle' | 'running' | 'restoring' | 'completed' | 'failed' | 'cancelled';
/** `unverified` is a window that ran but whose probe/load/reach evidence is
 *  missing: never a pass, never a hardware failure (Undervolt rows). */
export type AutoOcStepState = 'pending' | 'applying' | 'soaking' | 'passed' | 'failed' | 'unverified' | 'skipped';
export type AutoOcStageState = 'pending' | 'running' | 'passed' | 'held' | 'failed' | 'skipped';

/** The tuple captured before the first write; every exit path restores it. */
export interface AutoOcBaseline {
  gpuFreqOffsetMhz: number | null;
  gpuVoltOffsetV: number | null;
  powerLimitW: number | null;
  /** Raw VRAM clock value (whole MHz on Battlemage). */
  vramFreqOffsetGts?: number | null;
  /** The raw VF curve APPLIED when the sweep started.
   *
   * A core/core-offset sweep never writes a curve, so its restore must return
   * this curve exactly. Undervolt has its own stock-curve restore and leaves
   * this unset. */
  vfCurve?: Array<{ voltageV: number; freqMhz: number }> | null;
}

/** The verified profile in DISPLAY units; the modal converts to raw settings. */
export interface AutoOcProfile {
  gpuFreqOffsetMhz: number;
  gpuVoltOffsetV?: number;
  powerLimitW?: number;
  /** Display MHz, written back through the capability unit conversion. */
  vramFreqOffsetGts?: number;
  fanMode: 'auto';
}

export interface AutoOcRunStep {
  /** Host-reported record count; absent when the host did not report it. */
  wheaRecords?: number;
  stage: AutoOcStageName;
  value: number;
  state: AutoOcStepState;
  /** A row-specific caption (the VF search/VF overclock plans use it). */
  label?: string;
  /** Optional chip override for the shared progress band (VF plans). */
  chip?: string;
  /** Optional chip value when the label is a full caption. */
  chipValue?: string;
  /** Optional audit-table label for the shared core step table. */
  tableLabel?: string;
  outcome?: AutoOcSoakOutcome;
  detail?: string;
  causes?: RowCause[];
  /** The row is passed WITH a host note: its cause stays visible. */
  hostNote?: boolean;
  /** One-line load evidence for the row: probe coverage, unique traffic and
   *  the workload's ring depth, as the window actually measured them. */
  evidence?: string;
  tempC?: number | null;
  /** Report-only VRAM temperature observed in this step's window. */
  vramTempC?: number | null;
  /** NEW WHEA records during this step (errorCount - baselineErrorCount). */
  wheaCount?: number;
  tdrCount?: number;
  artifactCount?: number;
  /** WebView2 process-failure evidence for this row (driver-fault). */
  renderFault?: AutoOcRenderFault;
  /** Informational VRAM clock observed in the window and its stock delta. */
  observedMemMhz?: number | null;
  deltaMemMhz?: number | null;
  /** This row is a 60 s final-validation attempt, not a 20 s step. */
  finalValidation?: boolean;
}

export interface AutoOcStageResult {
  stage: AutoOcStageName;
  state: AutoOcStageState;
  /** Display-unit value kept for the profile (null when skipped). */
  winner: number | null;
  detail: string | null;
}

export interface AutoOcFailure {
  stage: AutoOcStageName;
  at: number;
  outcome: string;
  detail: string;
}

export interface AutoOcStatus {
  wheaWarningText?: string | null;
  wheaWarning?: import('./types.ts').WheaWarning | null;
  phase: AutoOcPhase;
  steps: AutoOcRunStep[];
  stages: AutoOcStageResult[];
  activeIndex: number;
  activeStage: AutoOcStageName | null;
  lastVerifiedMhz: number;
  failure: AutoOcFailure | null;
  /** Set when a thermal/TDR/artifact result aborted the whole sweep. */
  abortReason: string | null;
  restored: boolean;
  /** The final core validation passed. */
  validated: boolean;
  /** The validated core offset (MHz), when validated. */
  finalValidatedMhz: number | null;
  /** The effective VRAM clock kept by the stage (display MHz). */
  vramEffectiveMhz: number | null;
  /** The stock VRAM clock captured before the stage. */
  vramStockMhz: number | null;
  /** At least one VRAM step passed. */
  vramValidated: boolean;
  /** The user excluded the VRAM stage: no VRAM writes, no tuned VRAM claim. */
  vramExcluded?: boolean;
  /** The tuned settings were kept applied and the profile activated. */
  applied: boolean;
  /** A DEFERRED run validated a tuned tuple that is live but not saved: the
   *  result panel may apply or discard it. Always false on the immediate
   *  path, and false on every failure/cancellation. */
  resultReady: boolean;
  /** Core stage step size in display MHz (null when no core stage planned). */
  coreStepMhz: number | null;
  /** VRAM stage step size in display MHz (null when no VRAM stage planned). */
  vramStepMhz: number | null;
  /** The result includes a VRAM stage that actually ran. */
  vramIncluded: boolean;
  /** The exact kept-tuple message from the validation isolation search. */
  keptMessage?: string | null;
  /** The final OC mode. */
  ocMode: 'stock' | 'advanced' | null;
  profileSaved: boolean;
  profileActivated: boolean;
  activationStatus: string | null;
  activationMessage: string | null;
  /** The restore write/verify threw (null when it completed or merely failed to match). */
  restoreError: string | null;
  /** The journal file was removed after a verified restore. */
  journalCleared: boolean;
  /** A post-run cleanup step is still pending (the sweep journal could not be
   *  removed after a retry): a boot recovery may run on the next start. */
  cleanupPending?: boolean;
  /** The original OC mode was re-applied (true when there was nothing to do). */
  modeRestored: boolean;
  /** The host's revert fields from the terminal soak status (contract B1).
   *  Null when the host published none - the runner's own restore is separate. */
  revert?: StabilityRevert | null;
  profile: AutoOcProfile | null;
  message: string;
  startedAt: number;
  endedAt: number | null;
}

export interface AutoOcJournalEntry {
  phase: 'applying' | 'soaking' | 'step-back' | 'restoring';
  /** The stage whose control is being written (null on the restore write). */
  stage: AutoOcStageName | null;
  /** The display-unit control value being written. */
  target: number | null;
  lastVerifiedMhz: number;
}

export interface AutoOcRunApi {
  journal(entry: AutoOcJournalEntry): Promise<void>;
  clearJournal(): Promise<void>;
  /** Apply ONE control (display units) and require read-back verification. */
  applyControl(stage: AutoOcStageName, value: number): Promise<void>;
  /** The live VRAM clock in display MHz (null when unavailable). */
  readVram?(): Promise<number | null>;
  /** True when a foreign Stability run is already active before the sweep. */
  stabilityActive?(): Promise<boolean>;
  /** The user-facing reason the live VF curve blocks a core sweep, or null.
   *  A core sweep must start from the driver STOCK curve: the driver shares
   *  one tuning surface, so a nonzero core offset re-solves the curve. */
  curveRefusal?(): Promise<string | null>;
  /** Start one Stability run with THIS stage's stress test window. */
  /**
   * Start a Stability run. `probeInterval` is the workload's per-run probe
   * cadence (submissions between render-integrity checks); omitted = native
   * default.
   *
   * `validation` is set ONLY by a fixed-tuple validation start (one setting
   * under test, one purpose). Intermediate stages, the shared VRAM sessions and
   * multi-tuple validation sessions leave it unset: they are not validation
   * evidence for the applied tuple.
   *
   * `loadProfile` is set by every start the runner makes (the central
   * startSession seam defaults it to 'autonomous'); an older host that
   * ignores the key simply runs the legacy soak there.
   */
  startSoak(
    seconds: number,
    options?: { probeInterval?: number; validation?: boolean; loadProfile?: StabilityLoadProfile },
  ): Promise<string>;
  /** The modal merges the polled status with the pushed terminal event and
   *  never lets a null poll erase the last known status. */
  pollSoak(runId: string): Promise<(AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null>;
  cancelSoak(runId: string): Promise<void>;
  /** Apply the captured pre-sweep tuple (not zeros). */
  restoreBaseline(baseline: AutoOcBaseline): Promise<void>;
  /** True when the live read-back equals the captured pre-sweep tuple. */
  verifyBaseline(baseline: AutoOcBaseline): Promise<boolean>;
  /** Best-effort re-apply of the captured pre-run VF curve.
   *
   *  A core sweep never writes a curve, so it must never send the driver's
   *  reset-to-default. It CANNOT guarantee a byte-identical curve: the core
   *  offset and the curve share one tuning surface, so the driver re-solves
   *  the curve for the applied offset even after an exact re-apply. */
  preserveCurve?(): Promise<void>;
  restoreMode(): Promise<'stock' | 'advanced'>;
  /** Set the OC mode and return the driver's mode. */
  setMode(mode: 'stock' | 'advanced'): Promise<'stock' | 'advanced'>;
  /** Save the profile and activate its mapping; returns both outcomes. */
  saveProfile(profile: AutoOcProfile): Promise<{ saved: boolean; activated: boolean; status: string; message?: string }>;
  /** Apply a previously verified VF curve (crash-recovery retest only) and
   *  require the host's read-back verdict. The caller journals the restore
   *  target before this write. Optional: an older host offers no VF retest. */
  applyVerifiedCurve?(curve: Array<{ voltageV: number; freqMhz: number }>): Promise<void>;
  now(): number;
}

/** The one previously verified tuple an explicit retest re-applies. */
export interface AutoOcRetestTuple {
  /** The verified core offset (0 for a VF retest). */
  coreMhz: number;
  /** The verified VF curve to re-apply; null/absent on a core retest. */
  vfCurve?: Array<{ voltageV: number; freqMhz: number }> | null;
}

export interface AutoOcRunOptions {
  isCancelled(): boolean;
  onStatus(status: AutoOcStatus): void;
  sleep(ms: number): Promise<void>;
  pollMs?: number;
  /** What the host does when a soak aborts. The Auto Tuning modal passes
   *  'none' because the runner owns recovery; the terminal copy then never
   *  appends a host-revert sentence. */
  onAbort?: 'none' | 'restore-lkg' | 'reset-default';
  /** End the run with the validated tuple LIVE but not saved or activated,
   *  and expose it through a `resultReady` status for the result panel. The
   *  mode is promoted at run start. Default false keeps the immediate
   *  save/activate behaviour unchanged. */
  deferApply?: boolean;
  /** Explicit crash-recovery retest: re-apply ONE previously verified tuple
   *  and run the existing 60 s final validation instead of planning a sweep.
   *  It never writes VRAM (the verified summary records no VRAM clock) and
   *  never starts anything by itself - the caller starts the run. */
  retest?: AutoOcRetestTuple | null;
}

function snapshot(status: AutoOcStatus): AutoOcStatus {
  return {
    ...status,
    steps: status.steps.map((step) => ({ ...step })),
    stages: status.stages.map((stage) => ({ ...stage })),
    profile: status.profile ? { ...status.profile } : null,
    failure: status.failure ? { ...status.failure } : null,
  };
}

/** Build the verified profile from the stage winners. */
export function buildAutoOcProfile(
  plan: AutoOcStagedPlan,
  winners: Partial<Record<AutoOcStageName, number | null>>,
): AutoOcProfile {
  const core = winners.core;
  const profile: AutoOcProfile = {
    gpuFreqOffsetMhz: typeof core === 'number' && Number.isFinite(core) ? core : 0,
    fanMode: 'auto',
  };
  const pl = winners.pl;
  if (typeof pl === 'number' && Number.isFinite(pl)) profile.powerLimitW = pl;
  // The voltage value rides the profile at its live value when the stage is
  // supported; only an unsupported stage is omitted.
  const voltageStage = plan.stages.find((stage) => stage.stage === 'voltage');
  const voltage = winners.voltage;
  if (voltageStage?.supported === true && typeof voltage === 'number' && Number.isFinite(voltage)) {
    profile.gpuVoltOffsetV = voltage;
  }
  const vramStage = plan.stages.find((stage) => stage.stage === 'vram');
  const vram = winners.vram;
  if (vramStage?.supported === true && typeof vram === 'number' && Number.isFinite(vram)) {
    profile.vramFreqOffsetGts = vram;
  }
  return profile;
}

export async function runAutoOc(
  plan: AutoOcStagedPlan,
  baseline: AutoOcBaseline,
  api: AutoOcRunApi,
  options: AutoOcRunOptions,
): Promise<AutoOcStatus> {
  const planned = plan.stages.filter((stage) => stage.steps.length > 0 || stage.skipReason !== null);
  const status: AutoOcStatus = {
    phase: 'running',
    steps: planned.flatMap((stage) => stage.steps.map((value) => ({
      stage: stage.stage, value, state: 'pending' as const,
    }))),
    stages: planned.map((stage) => ({
      stage: stage.stage,
      state: stage.skipReason ? 'skipped' as const : 'pending' as const,
      winner: stage.skipReason ? null : (stage.current ?? (stage.stage === 'core' ? 0 : null)),
      detail: stage.skipDetail,
    })),
    activeIndex: -1,
    activeStage: null,
    lastVerifiedMhz: 0,
    failure: null,
    abortReason: null,
    restored: false,
    validated: false,
    finalValidatedMhz: null,
    vramEffectiveMhz: null,
    vramStockMhz: null,
    vramValidated: false,
    vramExcluded: false,
    applied: false,
    resultReady: false,
    coreStepMhz: null,
    vramStepMhz: null,
    vramIncluded: false,
    keptMessage: null,
    ocMode: null,
    profileSaved: false,
    profileActivated: false,
    activationStatus: null,
    activationMessage: null,
    restoreError: null,
    journalCleared: false,
    cleanupPending: false,
    modeRestored: false,
    profile: null,
    message: 'Checking the sweep plan…',
    startedAt: api.now(),
    endedAt: null,
  };
  const emit = (): void => options.onStatus(snapshot(status));
  /** Clear the sweep journal, retrying once. A persistent failure is REPORTED
   *  (journalCleared:false + cleanupPending), never folded into a clean finish:
   *  the tuple stays applied and a boot recovery may still run. */
  const clearJournalWithRetry = async (): Promise<boolean> => {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        await api.clearJournal();
        return true;
      } catch {
        // Retry once; the second failure is surfaced by the caller.
      }
    }
    return false;
  };
  const noWheaRows = new Set<number>();
  const pollTracked = async (id: string) => {
    const raw = await api.pollSoak(id);
    const sample = raw ? { ...raw, wheaRecords: normalizeWheaRecords(raw.wheaRecords) } : null;
    if (sample) {
      const records = sample.wheaRecords;
      const activeStep = status.steps[status.activeIndex];
      if (activeStep && records !== undefined) activeStep.wheaRecords = records;
      const warning = wheaCoverageWarning(sample.whea, sample.wheaWarning);
      if (warning) {
        if (!status.wheaWarningText || (status.wheaWarningText.includes('(unchecked)') && !warning.includes('(unchecked)'))) status.wheaWarningText = warning;
        if (status.activeIndex >= 0) noWheaRows.add(status.activeIndex);
      }
      if (sample.wheaWarning) status.wheaWarning ??= sample.wheaWarning;
    }
    return sample;
  };
  const pollMs = options.pollMs ?? 2000;
  // Opt-in DEFERRED apply: the validated tuple stays live and unsaved, and the
  // result is exposed for the fly-in. Absent/false keeps today's behaviour.
  const deferred = options.deferApply === true;
  const retest = options.retest ?? null;
  const cancelled = (): boolean => options.isCancelled();
  let cancelledByUser = false;
  let aborted = false;
  // Bounded TDR/soft-failure escalation ladder (shared with the classifier):
  // ONE consecutive-failure counter for the current recovery chain, across
  // artifact/TDR/soft-health failures alike. Each failure advances the
  // ladder (VRAM one step, VRAM another, then primary one step - see
  // planEscalationLadder); a passing 60 s retest resets the count to zero
  // for the next stage. Exhausting the ladder restores honestly.
  let consecutiveFailures = 0;
  // Host taxonomy: a benign window is a pass WITH a note, an inconclusive one
  // stops the ladder (the phase fails and the pre-sweep tuple is restored),
  // never a step-down. An absent class keeps every legacy rule exactly.
  let hostUnverified = false;
  interface HostCarrier {
    hostClass?: HostVerdictClass | null;
    hostReasons?: Array<{ code?: string | null; class?: string | null }> | null;
    hostNote?: string | null;
  }
  const hostClassOfResult = (result: HostCarrier | null | undefined): HostVerdictClass | null => hostClassOf(result?.hostClass);
  const hostBenign = (result: HostCarrier | null | undefined): boolean => hostClassOfResult(result) === 'benign';
  const hostInconclusive = (result: HostCarrier | null | undefined): boolean => hostClassOfResult(result) === 'inconclusive';
  const hostCauses = (result: HostCarrier | null | undefined): RowCause[] =>
    hostRowCauses(result?.hostReasons, hostClassOfResult(result));
  const hostNoteText = (result: HostCarrier | null | undefined): string =>
    hostNoteBody(result?.hostNote ?? hostRowNote(result?.hostReasons, hostClassOfResult(result))) || 'host-reported condition';
  /** Outcomes a benign host class may excuse: a hard fault never is. */
  const hostSoftOutcome = (outcome: string | null | undefined): boolean =>
    outcome === 'passed' || outcome === 'warning' || outcome === 'failed'
    || outcome === 'unavailable' || outcome === 'workload-hung';
  interface HostEvidenceCarrier extends HostCarrier {
    outcome?: string | null;
    whea?: number | null; tdr?: number | null; artifact?: number | null;
    artifactErrors?: number | null; thresholds?: number | null; abortReason?: string | null;
  }
  /** Hard counter/outcome evidence always wins over a benign host class. */
  const hostHardEvidence = (result: HostEvidenceCarrier | null | undefined): boolean =>
    Number(result?.tdr ?? 0) > 0 || Number(result?.whea ?? 0) > 0
    || Number(result?.artifact ?? 0) > 0 || Number(result?.artifactErrors ?? 0) > 0
    || Number(result?.thresholds ?? 0) > 0
    || ['tdr', 'device-removed', 'whea', 'artifact-error'].includes(String(result?.abortReason ?? ''))
    || ['tdr', 'artifact', 'whea', 'thermal', 'thermal-abort', 'driver-fault', 'health'].includes(String(result?.outcome ?? ''));
  /** A benign window the ladder may keep as a pass (never over hard evidence). */
  const hostBenignPass = (result: HostEvidenceCarrier | null | undefined): boolean =>
    hostBenign(result) && !hostHardEvidence(result) && hostSoftOutcome(result?.outcome);
  /**
   * The host taxonomy as the runner consumes it.
   *
   * A WebView2 process fault is a UI-process event, not a display-driver
   * setting failure: the approved default classifies it INCONCLUSIVE with its
   * own `render-fault` code. Some hosts still label that run `driver-fault`
   * (fatal), so the renderer names the evidence it actually has - but only when
   * no real driver/TDR/WHEA/Sysman fault counter is present, because those stay
   * FATAL. This can only downgrade to "stop and restore", never upgrade a
   * window to a pass.
   */
  const hostEvidence = (sample: AutoOcSoakStatus | null | undefined): HostCarrier => {
    const renderFault = renderFaultEvidence(sample);
    const hardEvidence = Number(sample?.driverFaultCount ?? 0) > 0
      || Number(sample?.tdrCount ?? 0) > 0
      || ['whea', 'tdr', 'device-removed', 'sysman-reset-required', 'sysman-memory-degraded']
        .includes(String(sample?.abortReason ?? ''));
    if (renderFault && !hardEvidence) {
      return {
        hostClass: 'inconclusive',
        hostReasons: [{ code: 'render-fault', class: 'inconclusive' }],
        hostNote: 'UI process fault (' + renderFault.kind + ')',
      };
    }
    return {
      hostClass: hostVerdictOf(sample),
      hostReasons: hostVerdictReasons(sample).map((reason) => ({ code: reason?.code ?? null, class: reason?.class ?? null })),
      hostNote: hostVerdictNote(sample),
    };
  };
  const isTdrEvidence = (input: {
    outcome?: string | null; abortReason?: string | null; tdrDelta?: number | null; causes?: RowCause[] | null;
  }): boolean => isAutoOcRecoverableTdrOutcome(input);
  /** The Sysman device-health faults that fail THIS window (step-local). */
  const softSysmanReason = (reason: string | null | undefined): boolean =>
    reason === 'sysman-reset-required' || reason === 'sysman-memory-degraded';
  const tdrRecoveryDetail = (kind: 'winner' | 'presweep'): string =>
    kind === 'winner' ? AUTO_OC_TDR_RECOVERY_LAST_VERIFIED_DETAIL : AUTO_OC_TDR_RECOVERY_PRESWEEP_DETAIL;
  let endedEarly = false;
  let fatalError = false;
  // The most recent terminal soak status's revert fields, when the host
  // published any. The runner never restores through this: it only reports it.
  let lastTerminalRevert: StabilityRevert | null = null;
  const revertFields = (status: unknown): StabilityRevert | null =>
    stabilityRevertFields(status as Partial<StabilityRevert> | null | undefined);
  const winners: Partial<Record<AutoOcStageName, number | null>> = {};
  // Every stage starts at its live value IN DISPLAY UNITS (the plan's own unit
  // space). The raw baseline is only used to restore/verify the pre-sweep
  // tuple; seeding a winner from it would write percent/mV as watts/volts.
  for (const stagePlan of plan.stages) {
    const current = stagePlan.stage === 'core' ? 0 : stagePlan.current;
    winners[stagePlan.stage] = typeof current === 'number' && Number.isFinite(current) ? current : null;
  }
  const stepIndex = (stage: AutoOcStageName, value: number): number =>
    status.steps.findIndex((step) => step.stage === stage && step.value === value);
  const setStep = (index: number, patch: Partial<AutoOcRunStep>): void => {
    if (index < 0) return;
    if (noWheaRows.has(index) && patch.detail && !patch.detail.includes('no WHEA coverage')) patch = { ...patch, detail: patch.detail + ' · no WHEA coverage' };
    status.steps[index] = { ...status.steps[index], ...patch,
      ...((patch.state === 'failed' || patch.state === 'unverified') && !patch.causes ? { causes: [{ kind: 'other' }] } : {}) };
    if (patch.state === 'passed' && !patch.hostNote) status.steps[index].causes = [];
    emit();
  };
  const setStage = (stage: AutoOcStageName, patch: Partial<AutoOcStageResult>): void => {
    const index = status.stages.findIndex((result) => result.stage === stage);
    if (index < 0) return;
    status.stages[index] = { ...status.stages[index], ...patch };
    emit();
  };
  /**
   * Persist the journal before an apply. A journal write is NOT an apply: when
   * the record cannot be written the control is never touched, so the failure
   * must not be reported as "apply".
   */
  const writeJournal = async (entry: AutoOcJournalEntry): Promise<string | null> => {
    try {
      await api.journal(entry);
      return null;
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  };

  const curveRefusal = api.curveRefusal ? await api.curveRefusal() : null;
  if (curveRefusal) {
    status.phase = 'failed';
    status.failure = { stage: 'core', at: 0, outcome: 'vf-curve-custom', detail: curveRefusal };
    status.message = curveRefusal;
    status.endedAt = api.now();
    emit();
    return snapshot(status);
  }

  if (api.stabilityActive && await api.stabilityActive()) {
    status.phase = 'failed';
    status.failure = {
      stage: 'pl', at: 0, outcome: 'stability-active',
      detail: 'A ' + STABILITY_TEST_NAME + ' run is already active. Stop it before running Auto Tuning.',
    };
    status.message = 'A ' + STABILITY_TEST_NAME + ' run is already active. Stop it before running Auto Tuning.';
    status.endedAt = api.now();
    emit();
    return snapshot(status);
  }

  /**
   * Start a Stability run, retrying briefly while the previous run's native
   * slot is still busy. A terminal status can be published just BEFORE the
   * slot is released, so `start` may still answer "already active" for a
   * moment after the run reports completion. Only that busy answer is retried;
   * every other start error surfaces immediately.
   */
  const startSession = async (
    seconds: number,
    label: string,
    probeInterval?: number,
    validation = false,
    loadProfile?: StabilityLoadProfile,
  ): Promise<string> => {
    let lastDetail = '';
    // Test-distributable default: every start this runner makes runs the
    // autonomous profile unless a caller explicitly asks for another one.
    const effectiveLoadProfile: StabilityLoadProfile = loadProfile ?? 'autonomous';
    for (let attempt = 0; attempt < 4; attempt += 1) {
      try {
        return await api.startSoak(seconds, {
          ...(probeInterval === undefined ? {} : { probeInterval }),
          ...(validation ? { validation: true } : {}),
          loadProfile: effectiveLoadProfile,
        });
      } catch (error) {
        lastDetail = error instanceof Error ? error.message : String(error);
        if (!/already active|already running|already started/i.test(lastDetail)) {
          throw new Error(label + ' could not start: ' + lastDetail);
        }
        if (attempt === 3) break;
        await options.sleep(pollMs);
      }
    }
    throw new Error(label + ' could not start: the previous ' + STABILITY_TEST_NAME + ' session is still active ('
      + lastDetail + ').');
  };

  const settleRecovery = async (
    runId: string,
    seed: (AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null,
  ): Promise<(AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null> => {
    const settled = await settleAutoOcRecovery(runId, seed, {
      pollSoak: (id) => pollTracked(id),
      now: () => api.now(),
      sleep: (ms) => options.sleep(ms),
    }, options.onAbort, pollMs);
    if (settled) lastTerminalRevert = revertFields(settled) ?? lastTerminalRevert;
    return settled;
  };

  const soak = async (
    stageSoakSeconds: number,
    label = 'The ' + STABILITY_TEST_NAME,
    /** ONLY a fixed-tuple validation start marks the run as validation. */
    validation = false,
    /** Explicit profile override; absent = autonomous (central seam default). */
    loadProfile?: StabilityLoadProfile,
    recoveryEvidence = false,
  ): Promise<SoakWindowResult> => {
    lastTerminalRevert = null;
    const soakSeconds = Number.isFinite(stageSoakSeconds) && stageSoakSeconds > 0
      ? stageSoakSeconds
      : plan.soakSeconds;
    // Every start runs the autonomous profile: validation starts map to it
    // explicitly here, and step windows reach it through the central
    // startSession default unless a caller passes an explicit profile.
    const runId = await startSession(soakSeconds, label, undefined, validation, validation ? 'autonomous' : loadProfile);
    const windowStart = api.now();
    const deadline = windowStart + (soakSeconds + 120) * 1000;
    let latest: (AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null = null;
    // Every soak is evidence by DELTA, exactly like a continuous-session
    // window: the status carries lifetime counters, so the counts at the
    // start of this window are the baseline.
    let base: AutoOcSoakStatus | null = null;
    try { base = await pollTracked(runId); } catch { base = null; }
    if (!base) {
      try { await api.cancelSoak(runId); } catch { /* already final */ }
      await settleRecovery(runId, null);
      return {
        outcome: 'unavailable',
        detail: 'The Stability run did not report a baseline, so the window is not verified.',
        tempC: null, vramTempC: null, whea: 0, tdr: 0, artifact: 0, samples: 0, checks: 0,
      };
    }
    const num = (value: unknown): number => {
      const parsed = Number(value ?? 0);
      return Number.isFinite(parsed) ? parsed : 0;
    };
    const deltas = () => ({
      samples: Math.max(0, num(latest?.sampleCount) - num(base?.sampleCount)),
      checks: Math.max(0, num(latest?.artifactChecks) - num(base?.artifactChecks)),
      artifacts: Math.max(0, num(latest?.artifactErrorCount) - num(base?.artifactErrorCount)),
      tdr: Math.max(0, num(latest?.tdrCount) - num(base?.tdrCount)),
      whea: Math.max(0, num(latest?.whea?.errorCount) - num(base?.whea?.errorCount)),
    });
    const counts = () => {
      const delta = deltas();
      return { whea: delta.whea, tdr: delta.tdr, artifact: delta.artifacts, samples: delta.samples, checks: delta.checks };
    };
    let lastFreshAt = api.now();
    let lastFreshCount = num(base.sampleCount);
    let recoveryTdrDelta = 0;
    let recoveryTdrReason: string | null = null;
    const stalled = async (now: number): Promise<SoakWindowResult> => {
      const observed = counts();
      const observedReason = latest?.abortReason ?? null;
      try { await api.cancelSoak(runId); } catch { /* already final */ }
      const settled = await settleRecovery(runId, null);
      if (recoveryEvidence && settled) latest = settled;
      const current = counts();
      if (recoveryEvidence) current.tdr = Math.max(current.tdr, observed.tdr, recoveryTdrDelta);
      const reason = recoveryEvidence
        ? (recoveryTdrReason ?? (observedReason === 'tdr' || observedReason === 'device-removed' ? observedReason : latest?.abortReason ?? observedReason))
        : null;
      const tdr = recoveryEvidence && (current.tdr > 0 || reason === 'tdr' || reason === 'device-removed');
      return {
        outcome: 'workload-hung',
        detail: 'No fresh sample for ' + Math.max(0, now - lastFreshAt) + ' ms; the device stopped reporting.',
        tempC: latest?.metrics?.currentTempC ?? null, vramTempC: latest?.metrics?.vramTempC ?? null,
        ...(recoveryEvidence ? { abortReason: reason, causes: tdr ? [{ kind: 'tdr' as const }] : undefined } : {}),
        ...current,
      };
    };
    while (api.now() < deadline) {
      await options.sleep(pollMs);
      if (cancelled()) {
        await api.cancelSoak(runId);
        await settleRecovery(runId, null);
        return {
          outcome: 'cancelled', detail: 'Cancelled by the user.',
          tempC: latest?.metrics?.currentTempC ?? null,
          vramTempC: latest?.metrics?.vramTempC ?? null,
          ...counts(),
        };
      }
      // A null poll (the status channel finalises to null) must never erase
      // the last known status - the pushed terminal event is the only proof.
      const polled = await pollTracked(runId);
      if (polled) latest = polled;
      if (recoveryEvidence && polled) {
        recoveryTdrDelta = Math.max(recoveryTdrDelta, deltas().tdr);
        if (polled.abortReason === 'tdr' || polled.abortReason === 'device-removed') recoveryTdrReason = polled.abortReason;
      }
      if (latest && latest.state === 'running') {
        const now = api.now();
        const count = num(latest.sampleCount);
        if (count > lastFreshCount) {
          if (lastFreshCount > 0 && now - lastFreshAt > 5000) {
            return stalled(now);
          }
          lastFreshAt = now;
          lastFreshCount = count;
        } else if (lastFreshCount > 0 && now - lastFreshAt > 5000) {
          return stalled(now);
        }
      }
      const temperature = typeof latest?.metrics?.currentTempC === 'number'
        && Number.isFinite(latest.metrics.currentTempC) ? latest.metrics.currentTempC : null;
      if (temperature !== null && temperature > plan.abortTemperatureC) {
        await api.cancelSoak(runId);
        await settleRecovery(runId, null);
        return {
          outcome: 'thermal-abort',
          detail: 'GPU reached ' + temperature + ' °C (limit ' + plan.abortTemperatureC + ' °C).',
          tempC: temperature,
          vramTempC: latest?.metrics?.vramTempC ?? null,
          ...counts(),
        };
      }
      // Any state other than 'running' is terminal (completed | aborted).
      if (latest && latest.state !== 'running') break;
    }
    if (!latest || latest.state === 'running') {
      // The soak never reported a terminal state: cancel the orphaned run and
      // refuse to treat the partial window as evidence. A timeout aborts the
      // whole sweep (no stage step-back on absent proof).
      try { await api.cancelSoak(runId); } catch { /* already finalised */ }
      await settleRecovery(runId, null);
      return {
        outcome: 'timeout',
        detail: 'The Stability run did not report a terminal state within the stability test window.',
        tempC: latest?.metrics?.currentTempC ?? null,
        vramTempC: latest?.metrics?.vramTempC ?? null,
        ...counts(),
      };
    }
    const settledTerminal = await settleRecovery(runId, latest);
    if (settledTerminal) latest = settledTerminal;
    lastTerminalRevert = revertFields(latest) ?? lastTerminalRevert;
    // Classify the WINDOW, not the lifetime totals.
    const delta = deltas();
    const windowView: AutoOcSoakStatus = {
      ...latest,
      sampleCount: delta.samples,
      artifactChecks: delta.checks,
      artifactErrorCount: delta.artifacts,
      tdrCount: delta.tdr,
      whea: {
        ...(latest?.whea ?? {}),
        errorCount: delta.whea,
        baselineErrorCount: 0,
      },
    };
    const stress = windowStress({
      baseStatus: base,
      latestStatus: latest,
      elapsedMs: Math.max(0, api.now() - windowStart),
      checks: delta.checks,
    });
    const classified = classifyAutoOcSoak(windowView, plan.abortTemperatureC, stageSoakSeconds);
    const host = hostEvidence(latest);
    const effectiveHostClass = host.hostClass;
    const hostNote = classified.hostNote ?? host.hostNote;
    // The device-health lane is advisory here too: a clean window passes and
    // names the lane instead of failing on an unreadable monitor.
    const laneUnavailable = !!latest?.sysman
      && (latest.sysman.available === false
        || (typeof latest.sysman.error === 'string' && latest.sysman.error.length > 0));
    // A terminal status can be visible while the native slot is still active.
    // Join it before a later stage starts another run.
    try { await api.cancelSoak(runId); } catch { /* already finalised */ }
    // A clean-counter window that was not stressing the GPU is not a pass: the
    // step is inconclusive and the sweep must step back (R5). The gate lives
    // HERE as well as in runWindow so both soak shapes agree.
    const verdict = stress.collapsed && classified.outcome === 'passed'
      ? {
        outcome: 'failed' as const,
        detail: (stress.inconclusive ?? 'The workload was not stressing the GPU in this window.')
          + ' The step is not verified; the sweep steps back.',
      }
      : classified;
    const causes: RowCause[] = [];
    if (verdict.outcome !== 'passed') {
      if (delta.artifacts > 0 || latest?.abortReason === 'artifact-error') causes.push({ kind: 'artifact' });
      if (delta.tdr > 0 || latest?.abortReason === 'tdr') causes.push({ kind: 'tdr' });
      if (delta.whea > 0 || latest?.abortReason === 'whea') causes.push({ kind: 'whea' });
      if (verdict.outcome === 'driver-fault') causes.push({ kind: 'driver-fault' });
      if (classified.outcome === 'warning' && Number(windowView.thresholdBreaches ?? 0) > 0) causes.push({ kind: 'threshold' });
      if (stress.collapsed && classified.outcome === 'passed') {
        causes.push({ kind: 'load-collapse', text: (Number(stress.bytesPerSec) / 1e9).toFixed(1) + ' GB/s below ' + (AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC / 1e9) + ' GB/s floor' });
      }
      if (!causes.length) causes.push(...hostCauses(host));
      if (!causes.length) causes.push({ kind: 'other' });
    } else if (effectiveHostClass === 'benign') {
      causes.push(...hostCauses(host));
    }
    return {
      ...verdict, causes, abortReason: latest?.abortReason ?? null,
      hostClass: effectiveHostClass,
      hostReasons: host.hostReasons,
      hostNote,
      detail: verdict.outcome === 'passed' && laneUnavailable
        ? verdict.detail + ' ' + SYS_LANE_ADVISORY
        : verdict.outcome === 'passed' && effectiveHostClass === 'benign' && hostNote && !verdict.detail.includes(hostNote)
          ? verdict.detail + ' Host note: ' + hostNote + '.'
          : verdict.outcome !== 'passed' && hostNote && !verdict.detail.includes(hostNote)
            ? verdict.detail + ' Host: ' + hostNote + '.'
            : verdict.detail,
      tempC: latest?.metrics?.currentTempC ?? null,
      vramTempC: latest?.metrics?.vramTempC ?? null,
      renderFault: renderFaultEvidence(latest),
      stress,
      evidence: stress.measured ? stress.summary : undefined,
      ...counts(),
    };
  };

  type CoreWindowOutcome = 'passed' | 'failed' | 'thermal' | 'health' | 'hung' | 'aborted' | 'cancelled' | 'driver-fault' | 'unverified';

  /** One terminal Stability window's verdict and in-window evidence deltas. */
  interface SoakWindowResult {
    outcome: AutoOcSoakOutcome;
    detail: string;
    causes?: RowCause[];
    tempC: number | null;
    vramTempC: number | null;
    whea: number;
    tdr: number;
    artifact: number;
    samples: number;
    checks: number;
    renderFault?: AutoOcRenderFault | null;
    /** The window's load evidence (coverage, unique traffic, ring depth). */
    stress?: AutoOcStressEvidence;
    /** One-line evidence shown on the row. */
    evidence?: string;
    /** Native abort reason of the terminal status (tdr evidence lane). */
    abortReason?: string | null;
    /** Host taxonomy class (null/absent = legacy host). */
    hostClass?: HostVerdictClass | null;
    hostReasons?: Array<{ code?: string | null; class?: string | null }> | null;
    hostNote?: string | null;
  }

  /**
   * Probe cadence for the session that hosts the VRAM steps: one
   * render-integrity check on EVERY workload submission (interval 1). A VRAM
   * step is the window where corruption is most likely, and the readback is a
   * 64-row band of a 3072-row target, so it stays a small fraction of the
   * submission. Standalone windows (PL soak, 60 s validation) keep the native
   * default of 8, which is cheaper over a long window.
   *
   * A FULL-target probe was considered and rejected: the target is 3072x3072
   * RGBA (36 MiB), so every submission would add a 36 MiB GPU->CPU readback plus
   * a 36 MiB compare while the workload itself is memory-bandwidth bound. That
   * disturbs the load the VRAM window is supposed to measure. The rotating
   * 64-row band is the honest compromise; its coverage is reported per row.
   */
  const AUTO_OC_VRAM_PROBE_INTERVAL = 1;

  /**
   * A row whose sample feed stopped reporting owns the hang. The next row must
   * consume this instead of starting a fresh window on a setting that inherits
   * an unresolved hang.
   */
  interface HangCarry {
    index: number;
    value: number;
    /**
     * The row closed on a stale tail, so a stall in the next window is the
     * previous row's unresolved hang rather than the new setting's fault.
     */
    suspect: boolean;
    samples: number;
    checks: number;
    tempC: number | null;
    vramTempC: number | null;
    observedMhz: number | null;
    /** Real window duration, so the row can report checks/second. */
    elapsedMs?: number;
  }

  /** A window whose last sample predates its close by this much is suspect. */
  const TAIL_SUSPECT_MS = 2000;

  /** The advisory copy for an unreadable read-only device-health lane. */
  const SYS_LANE_ADVISORY = 'Device-health lane unavailable (advisory); observed WHEA/TDR/artifact faults still gate this window.';

  /** Render-integrity checks per second over the window's real duration. */
  const checkRate = (
    checks: number | null | undefined,
    elapsedMs: number | null | undefined,
  ): number | null => {
    const count = Number(checks ?? 0);
    const ms = Number(elapsedMs ?? 0);
    if (!Number.isFinite(count) || !Number.isFinite(ms) || ms <= 0) return null;
    return count / (ms / 1000);
  };

  /** A number the status actually carried (null/undefined is NOT zero). */
  const finiteOrNull = (value: unknown): number | null =>
    typeof value === 'number' && Number.isFinite(value) ? value : null;

  /**
   * The window's load evidence: probe coverage (checks/s), the unique-DRAM
   * traffic it actually retired, and the workload ring depth.
   *
   * `probeCoverage.checksPerSec` is preferred when the host published it (the
   * report carries it); otherwise it is derived from this window's own check
   * delta, which is the same quantity. The byte rate is derived from the
   * CUMULATIVE counter's delta so a window cannot borrow another window's good
   * traffic through the host's since-start average.
   */
  const windowStress = (input: {
    baseStatus: AutoOcSoakStatus | null | undefined;
    latestStatus: AutoOcSoakStatus | null | undefined;
    elapsedMs: number | null | undefined;
    checks: number | null | undefined;
  }): AutoOcStressEvidence => {
    const baseBytes = finiteOrNull(input.baseStatus?.workloadUniqueBytes);
    const latestBytes = finiteOrNull(input.latestStatus?.workloadUniqueBytes);
    const publishedChecks = finiteOrNull(input.latestStatus?.probeCoverage?.checksPerSec);
    return autoOcStressEvidence({
      uniqueBytes: baseBytes !== null && latestBytes !== null
        ? Math.max(0, latestBytes - baseBytes)
        : null,
      elapsedMs: finiteOrNull(input.elapsedMs),
      publishedBytesPerSec: finiteOrNull(input.latestStatus?.workloadUniqueBytesPerSec),
      framesInFlight: finiteOrNull(input.latestStatus?.workloadFramesInFlight),
      checksPerSec: publishedChecks ?? checkRate(input.checks, input.elapsedMs),
    });
  };

  /** " (14 samples, 14 checks, 60 °C)" — the evidence the blamed row measured. */
  const hangFacts = (facts: HangCarry | null | undefined): string => {
    if (!facts) return '';
    const parts = [
      facts.samples + (facts.samples === 1 ? ' sample' : ' samples'),
      facts.checks + (facts.checks === 1 ? ' check' : ' checks'),
    ];
    if (typeof facts.tempC === 'number' && Number.isFinite(facts.tempC)) parts.push(facts.tempC + ' °C');
    return ' (' + parts.join(', ') + ')';
  };

  /** "8 checks, 1.0/s" — the coverage a row actually measured. */
  const windowCoverage = (checks: number, elapsedMs: number | null | undefined): string => {
    const rate = checkRate(checks, elapsedMs);
    return checks + (checks === 1 ? ' check' : ' checks') + ', '
      + (rate === null ? '—' : rate.toFixed(1)) + '/s';
  };

  interface CoreWindowResult {
    outcome: CoreWindowOutcome;
    detail: string;
    causes?: RowCause[];
    tempC: number | null;
    /** Report-only VRAM temperature peak observed in this window. */
    vramTempC?: number | null;
    memMhz: number | null;
    samples: number;
    artifacts: number;
    whea: number;
    tdr: number;
    artifactErrors: number;
    thresholds: number;
    /** The WHEA monitor could not prove continuous coverage (advisory). */
    wheaUnavailable: boolean;
    /** The Sysman device-health lane could not be read. ADVISORY only: it is
     *  recorded on the row and never turns a window into "not verified". */
    sysmanUnavailable?: boolean;
    /** The VRAM workload's allocation state during the window. */
    allocationComplete: boolean | null;
    sharedVerdict?: ReturnType<typeof classifyWindow>;
    /** The window's load evidence (coverage, unique traffic, ring depth). */
    stress?: AutoOcStressEvidence;
    /** One-line evidence shown on the row. */
    evidence?: string;
    /** The host ended the continuous session while this window was running. */
    sessionEnded?: boolean;
    /** Wall time the window actually covered (an abort can end it early). */
    elapsedMs?: number;
    /** Absolute time of the last fresh sample this window observed. */
    lastFreshAt?: number;
    /** The session's lifetime sample count at that moment. */
    lastFreshCount?: number;
    /** How stale the feed was when the window closed. */
    staleMsAtEnd?: number;
    /** Row whose setting the feed stopped under, when the hang is inherited. */
    inheritedFrom?: number;
    /** WebView2 process-failure evidence that failed this window. */
    renderFault?: AutoOcRenderFault | null;
    /** Native abort reason of the terminal sample (tdr evidence lane). */
    abortReason?: string | null;
    /** The evidence timestamp predates this window, so it belongs to the row
     *  that was active when the event landed (the previous row). */
    faultBeforeWindow?: boolean;
    /** The session never reported a running state: nothing was tested. */
    sessionNeverStarted?: boolean;
    /** Host taxonomy class (null/absent = legacy host). */
    hostClass?: HostVerdictClass | null;
    hostReasons?: Array<{ code?: string | null; class?: string | null }> | null;
    hostNote?: string | null;
  }

  const waitForRunning = async (runId: string, timeoutMs: number, label: string): Promise<CoreWindowResult | null> => {
    const deadline = api.now() + timeoutMs;
    while (api.now() < deadline) {
      if (cancelled()) {
        cancelledByUser = true;
        return null;
      }
      const sample = await pollTracked(runId);
      if (sample?.state === 'running') {
        return {
          outcome: 'passed', detail: '', tempC: null, memMhz: null,
          samples: 0, artifacts: 0, whea: 0, tdr: 0, artifactErrors: 0, thresholds: 0, wheaUnavailable: false, allocationComplete: null,
        };
      }
      if (sample) {
        // The session already ended. If a WebView2 process fault is what
        // ended it, the evidence belongs to the row that was active when it
        // landed (the previous row), not to the setting just applied.
        const renderFault = renderFaultEvidence(sample);
        // Preserve the terminal sample's counters/causes: a session that ends
        // before running may still carry the fault evidence (counters with a
        // null abortReason), and downstream classification must see it
        // instead of a zeroed window.
        const terminalCounters = {
          tempC: typeof sample.metrics?.currentTempC === 'number' ? sample.metrics.currentTempC : null,
          memMhz: typeof sample.metrics?.vramClockMhz === 'number' ? sample.metrics.vramClockMhz : null,
          samples: Number(sample.sampleCount ?? 0),
          artifacts: Number(sample.artifactChecks ?? 0),
          whea: Number(sample.whea?.errorCount ?? 0),
          tdr: Number(sample.tdrCount ?? 0),
          artifactErrors: Number(sample.artifactErrorCount ?? 0),
          thresholds: Number(sample.thresholdBreaches ?? 0),
          wheaUnavailable: wheaCoverageWarning(sample.whea, sample.wheaWarning) !== null,
          allocationComplete: typeof sample.vramAllocationComplete === 'boolean' ? sample.vramAllocationComplete : null,
        };
        const terminalCauses: RowCause[] = [];
        if (terminalCounters.artifactErrors > 0 || sample.abortReason === 'artifact-error') terminalCauses.push({ kind: 'artifact' });
        if (terminalCounters.tdr > 0 || sample.abortReason === 'tdr') terminalCauses.push({ kind: 'tdr' });
        if (terminalCounters.whea > 0 || sample.abortReason === 'whea') terminalCauses.push({ kind: 'whea' });
        if (terminalCounters.thresholds > 0) terminalCauses.push({ kind: 'threshold' });
        if (renderFault || sample.abortReason === 'driver-fault') {
          return {
            outcome: 'driver-fault', causes: [{ kind: 'driver-fault' }, ...terminalCauses],
            detail: renderFault
              ? 'WebView2 ' + renderFault.kind + ' was reported before the ' + label
                + ' window could start (driver-fault); the previous row is failed and stepped back.'
              : 'A Display driver fault ended the ' + label + ' session before its window could start.',
            ...terminalCounters,
            renderFault, faultBeforeWindow: true,
            hostClass: hostVerdictOf(sample),
            hostReasons: hostVerdictReasons(sample).map((reason) => ({ code: reason?.code ?? null, class: reason?.class ?? null })),
            hostNote: hostVerdictNote(sample),
          };
        }
        return {
          outcome: 'aborted', abortReason: sample.abortReason ?? null, sessionEnded: true, causes: terminalCauses,
          detail: label + ' session ended before the window could start.',
          ...terminalCounters,
          hostClass: hostVerdictOf(sample),
          hostReasons: hostVerdictReasons(sample).map((reason) => ({ code: reason?.code ?? null, class: reason?.class ?? null })),
          hostNote: hostVerdictNote(sample),
        };
      }
      await options.sleep(pollMs);
    }
    return {
      outcome: 'aborted', sessionNeverStarted: true, detail: label + ' session did not report a running state.',
      tempC: null, memMhz: null, samples: 0, artifacts: 0, whea: 0, tdr: 0, artifactErrors: 0, thresholds: 0, wheaUnavailable: false, allocationComplete: null,
    };
  };

  /**
   * Poll a bounded window on an already-running continuous session. The
   * window is evidence by deltas; a still-running session is valid (unlike a
   * terminal soak, which ends the run). Thermal/health events are reported to
   * the caller so VRAM can step down instead of aborting the sweep.
   */
  const runWindow = async (
    runId: string,
    seconds: number,
    label: string,
    carried?: HangCarry,
  ): Promise<CoreWindowResult> => {
    lastTerminalRevert = null;
    const started = await waitForRunning(runId, 30_000, label);
    if (!started) {
      return {
        outcome: cancelledByUser ? 'cancelled' : 'aborted',
        detail: cancelledByUser ? 'Cancelled.' : label + ' session did not start.',
        tempC: null, memMhz: null, samples: 0, artifacts: 0, whea: 0, tdr: 0, artifactErrors: 0, thresholds: 0, wheaUnavailable: false, allocationComplete: null,
      };
    }
    if (started.sessionNeverStarted === true) return started;
    let latest = await pollTracked(runId);
    // A session that already ended before this window: its terminal counters
    // are the window evidence. Basing deltas on that same terminal sample
    // would zero them, so the baseline is empty and the terminal counters
    // flow into classification at full value.
    const base = started.outcome === 'passed' ? latest : null;
    const number = (value: number | null | undefined): number => {
      const parsed = Number(value ?? 0);
      return Number.isFinite(parsed) ? parsed : 0;
    };
    const baseSamples = number(base?.sampleCount);
    const baseArtifacts = number(base?.artifactChecks);
    const baseWhea = number(base?.whea?.errorCount);
    const baseTdr = number(base?.tdrCount);
    const baseArtifactErrors = number(base?.artifactErrorCount);
    const baseThresholds = number(base?.thresholdBreaches);
    let maxTemp: number | null = null;
    let maxVramTemp: number | null = null;
    let maxMem: number | null = null;
    const windowStart = api.now();
    let terminal = false;
    let terminalSample: typeof latest = null;
    // Freshness is measured inside THIS window. The carry only decides who owns
    // a stall: a window that never sees a fresh sample inherits the previous
    // row's unresolved hang, but only when that row ended on a stale tail.
    let lastFreshAt = windowStart;
    let lastFreshCount = baseSamples;
    let freshSeen = false;
    let hangInherited = false;
    let hangAt = 0;
    const deadline = windowStart + seconds * 1000;
    while (api.now() < deadline) {
      if (cancelled()) {
        cancelledByUser = true;
        try { await api.cancelSoak(runId); } catch { /* already final */ }
        await settleRecovery(runId, null);
        return {
          outcome: 'cancelled', detail: 'Cancelled by the user.',
          tempC: maxTemp, memMhz: maxMem, samples: 0, artifacts: 0, whea: 0, tdr: 0, artifactErrors: 0, thresholds: 0, wheaUnavailable: false, allocationComplete: null,
        };
      }
      await options.sleep(Math.min(pollMs, 1000));
      const sample = await pollTracked(runId);
      if (sample) latest = sample;
      if (latest && latest.state === 'running') {
        const now = api.now();
        const count = number(latest.sampleCount);
        if (count > lastFreshCount) {
          // A feed that recovers is not a hang; only a feed that keeps
          // failing to advance past the 5 s threshold is.
          freshSeen = true;
          lastFreshAt = now;
          lastFreshCount = count;
        } else if (lastFreshCount > 0 && now - lastFreshAt > 5000) {
          hangAt = now;
          hangInherited = carried?.suspect === true && !freshSeen;
          break;
        }
      }
      if (latest && latest.state !== 'running') {
        // The host ended the continuous session. Finish the window's delta
        // accounting first: a normal failed step must remain a step failure,
        // not become a fatal "session ended" before the revert/validation.
        terminal = true;
        terminalSample = latest;
        break;
      }
      // A missing metric must stay missing: Number(null) is 0, which would
      // read as a real 0 °C and defeat the thermal gate.
      const temperature = typeof latest?.metrics?.currentTempC === 'number'
        && Number.isFinite(latest.metrics.currentTempC) ? latest.metrics.currentTempC : null;
      if (temperature !== null) maxTemp = maxTemp === null ? temperature : Math.max(maxTemp, temperature);
      const vramTemperature = typeof latest?.metrics?.vramTempC === 'number'
        && Number.isFinite(latest.metrics.vramTempC) ? latest.metrics.vramTempC : null;
      if (vramTemperature !== null) {
        maxVramTemp = maxVramTemp === null ? vramTemperature : Math.max(maxVramTemp, vramTemperature);
      }
      const memory = typeof latest?.metrics?.vramClockMhz === 'number'
        && Number.isFinite(latest.metrics.vramClockMhz) ? latest.metrics.vramClockMhz : null;
      if (memory !== null) maxMem = maxMem === null ? memory : Math.max(maxMem, memory);
      if (label === 'VRAM' && sample && typeof sample.artifactErrorCount === 'number'
        && Number.isFinite(sample.artifactErrorCount) && typeof base?.artifactErrorCount === 'number'
        && Number.isFinite(base.artifactErrorCount) && sample.artifactErrorCount > base.artifactErrorCount) {
        await api.cancelSoak(runId);
        break;
      }
    }
    if (terminal && terminalSample) {
      const settledTerminal = await settleRecovery(runId, terminalSample);
      if (settledTerminal) terminalSample = { ...settledTerminal, wheaRecords: normalizeWheaRecords(settledTerminal.wheaRecords) };
      lastTerminalRevert = revertFields(terminalSample) ?? lastTerminalRevert;
    }
    const samples = Math.max(0, number(latest?.sampleCount) - baseSamples);
    const artifacts = Math.max(0, number(latest?.artifactChecks) - baseArtifacts);
    const whea = Math.max(0, number(latest?.whea?.errorCount) - baseWhea);
    const tdr = Math.max(0, number(latest?.tdrCount) - baseTdr);
    const artifactErrors = Math.max(0, number(latest?.artifactErrorCount) - baseArtifactErrors);
    const thresholds = Math.max(0, number(latest?.thresholdBreaches) - baseThresholds);
    const wheaUnavailable = wheaCoverageWarning(latest?.whea, latest?.wheaWarning) !== null;
    const allocationComplete = typeof latest?.vramAllocationComplete === 'boolean'
      ? latest.vramAllocationComplete
      : null;
    // The Sysman device-health lane is ADVISORY. On cards whose Level Zero
    // `stype` constants are unverified the lane is permanently unavailable;
    // gating every window on it made live Auto Tuning unrunnable. The lane is
    // still read and recorded on the row, and a lane that IS available still
    // aborts a step through the session's `sysman-reset-required` reason.
    // WHEA coverage gaps are advisory; actual WHEA events still gate.
    const sysmanUnavailable = !!latest?.sysman
      && (latest.sysman.available === false
        || (typeof latest.sysman.error === 'string' && latest.sysman.error.length > 0));
    const closedAt = api.now();
    // A tail that stopped reporting must not close the row green: the deadline
    // can arrive before the timeout does. The row still owns the hang.
    const staleMsAtEnd = Math.max(0, closedAt - lastFreshAt);
    if (!terminal && hangAt === 0 && lastFreshCount > 0 && staleMsAtEnd > 5000) {
      hangAt = closedAt;
      hangInherited = carried?.suspect === true && !freshSeen;
    }
    const elapsedMs = Math.max(0, closedAt - windowStart);
    const stress = windowStress({
      baseStatus: base,
      latestStatus: latest,
      elapsedMs,
      checks: artifacts,
    });
    const host = hostEvidence(latest);
    const sharedVerdict = classifyWindow(buildAutoOcWindowInput(base, latest, {
      tempC: maxTemp, temperatureLimitC: plan.abortTemperatureC,
      baseBytes: base?.workloadUniqueBytes, latestBytes: latest?.workloadUniqueBytes,
      elapsedMs, publishedBytesPerSec: latest?.workloadUniqueBytesPerSec ?? null, allocationComplete,
      terminalAbortReason: terminalSample?.abortReason ?? null,
      hostClass: host.hostClass,
    }));
    const result = (outcome: CoreWindowOutcome, detail: string, extra?: Partial<CoreWindowResult>): CoreWindowResult => ({
      causes: outcome === 'passed'
        ? (host.hostClass === 'benign' ? hostCauses(host) : [])
        : (() => {
          const causes: RowCause[] = [];
          if (outcome === 'health' || outcome === 'driver-fault') {
            if (artifactErrors > 0 || terminalSample?.abortReason === 'artifact-error') causes.push({ kind: 'artifact' });
            if (tdr > 0 || terminalSample?.abortReason === 'tdr') causes.push({ kind: 'tdr' });
            if (whea > 0 || terminalSample?.abortReason === 'whea') causes.push({ kind: 'whea' });
            if (outcome === 'driver-fault') causes.push({ kind: 'driver-fault' });
          }
          if (!causes.length) causes.push(...hostCauses(host));
          if (!causes.length) causes.push({ kind: 'other' });
          return causes;
        })(),
      hostClass: host.hostClass, hostReasons: host.hostReasons, hostNote: host.hostNote,
      outcome,
      abortReason: terminalSample?.abortReason ?? null,
      detail: sysmanUnavailable && outcome === 'passed'
        ? (detail.length > 0 ? detail + ' ' : '') + SYS_LANE_ADVISORY
        : detail,
      tempC: maxTemp, vramTempC: maxVramTemp, memMhz: maxMem,
      samples, artifacts, whea, tdr, artifactErrors, thresholds, wheaUnavailable, allocationComplete,
      sysmanUnavailable, stress, sharedVerdict,
      sessionEnded: terminal, lastFreshAt, lastFreshCount, staleMsAtEnd, elapsedMs,
      evidence: stress.measured ? stress.summary : undefined,
      ...extra,
    });
    if (hangAt > 0) {
      const hung = result('hung', 'No fresh sample for ' + Math.max(0, hangAt - lastFreshAt)
        + ' ms; the device stopped reporting. Timeout: 5000 ms.', { sessionEnded: true });
      // The feed died before this window's setting was ever exercised.
      if (hangInherited && carried) hung.inheritedFrom = carried.index;
      return hung;
    }
    if (terminal && terminalSample) {
      const endedOutcome = String(terminalSample.outcome ?? '');
      if (endedOutcome === 'cancelled') {
        // The end-of-window probe runs while the workload stops, so a cancelled
        // terminal can still carry a fresh artifact/TDR. Evidence wins: a window
        // must never pass on corruption just because the runner cancelled it.
        if (tdr > 0 || artifactErrors > 0 || whea > 0) {
          return result('health', (tdr + artifactErrors + whea) + ' new hardware event(s) in the ' + label + ' window.');
        }
        return result('cancelled', 'Cancelled.');
      }
      if (endedOutcome === 'failed' || endedOutcome === 'warning') {
        return result('failed', label + ' reported ' + endedOutcome + ' before the window completed.');
      }
      if (String(terminalSample.state) === 'aborted') {
        if (softSysmanReason(terminalSample.abortReason)) {
          return result('health', terminalSample.abortReason === 'sysman-memory-degraded'
            ? 'Sysman reported degraded memory (sysman-memory-degraded) in the ' + label + ' window, so it is not verified.'
            : 'Sysman required a device reset (sysman-reset-required) in the ' + label + ' window, so it is not verified.');
        }
        const renderFault = renderFaultEvidence(terminalSample);
        if (renderFault || terminalSample.abortReason === 'driver-fault') {
          // A WebView2 process failure is evidence that the workload counters
          // cannot clear. If it landed before this window opened it belongs to
          // the previous row; either way the window fails.
          const beforeWindow = renderFault?.at != null && renderFault.at < windowStart;
          return result('driver-fault',
            renderFault
              ? 'WebView2 ' + renderFault.kind + ' was reported during the ' + label
                + ' window (driver-fault); the row is failed and stepped back.'
              : 'A Display driver fault occurred in the ' + label + ' window.',
            { renderFault, faultBeforeWindow: beforeWindow });
        }
        if (typeof maxTemp === 'number' && maxTemp > plan.abortTemperatureC) {
          return result('thermal', 'GPU reached ' + maxTemp + ' °C (limit ' + plan.abortTemperatureC + ' °C).');
        }
        if (tdr > 0 || artifactErrors > 0 || whea > 0) {
          return result('health', (tdr + artifactErrors + whea) + ' new hardware event(s) in the ' + label + ' window.');
        }
        // A workload/render-integrity stop is a failed STEP, not a dead host:
        // the session ended because the setting failed, so the row is stepped
        // back and the last-good tuple is validated. The abort reason is the
        // evidence even when the counters snapshot before the increment.
        const softEnd = String(terminalSample.abortReason ?? '');
        if (sharedVerdict.cause === 'artifact-abort') {
          return result('health', 'The stability workload stopped on a render-integrity mismatch in the '
            + label + ' window; the step is not verified.', { artifactErrors: Math.max(artifactErrors, 1) });
        }
        if (softEnd === 'whea') {
          return result('health', 'A WHEA error ended the ' + label + ' window; the step is not verified.',
            { whea: Math.max(whea, 1) });
        }
        if (softEnd === 'workload-hung' || softEnd === 'workload-stalled') {
          // 'workload-stalled' is the renamed progress watchdog: the GPU stopped
          // retiring work. It is a hang row, never a pass.
          return result('hung', 'The stability workload stopped retiring work in the ' + label
            + ' window; the step is not verified.');
        }
        if (softEnd === 'tdr') {
          // A device-removed / TDR stop ends the session. Name the evidence
          // explicitly instead of letting the reason fall through to a generic
          // abort message; the window is still a hard non-pass.
          return result('aborted', vramSessionEndedMessage(
            label, elapsedMs, seconds * 1000, 'tdr (the GPU was reset or the device was removed)',
          ), { causes: [{ kind: 'tdr' }] });
        }
        if (softEnd === 'gpu-temperature') {
          const terminalTemp = typeof terminalSample.metrics?.currentTempC === 'number'
            ? terminalSample.metrics.currentTempC : maxTemp;
          return result('thermal', 'GPU reached ' + terminalTemp + ' °C (gpu-temperature) in the ' + label + ' window.');
        }
        if (softEnd === 'artifact-progress' || softEnd === 'workload-error' || softEnd === 'not-stressing') {
          return result('failed', 'The stability workload stopped before the ' + label
            + ' window completed; the step is not verified.');
        }
        return result('aborted', vramSessionEndedMessage(
          label, elapsedMs, seconds * 1000,
          terminalSample.abortReason ?? 'the host aborted the session',
        ));
      }
      if (endedOutcome === 'passed' || endedOutcome === 'completed' || endedOutcome === '') {
        if (elapsedMs < seconds * 1000 - Math.max(pollMs, 50)) {
          return result('aborted', vramSessionEndedMessage(label, elapsedMs, seconds * 1000), { causes: [{ kind: 'early-session-end', text: 'session ended after ' + Math.round(elapsedMs) + ' ms of ' + Math.round(seconds * 1000) + ' ms' }] });
        }
      }
    }
    if (sharedVerdict.verdict === 'unverified') {
      return result('unverified', 'Unverified: ' + (host.hostNote ?? 'the host window was inconclusive') + '. The ladder stops.');
    }
    if (sharedVerdict.cause === 'thermal-missing') {
      return result('failed', 'No temperature sample in the ' + label + ' window, so the thermal gate could not run.');
    }
    if (sharedVerdict.cause === 'thermal') {
      return result('thermal', 'GPU reached ' + maxTemp + ' °C (limit ' + plan.abortTemperatureC + ' °C).');
    }
    if (sharedVerdict.cause === 'health') {
      return result('health', (tdr + artifactErrors + whea) + ' new hardware event(s) in the ' + label + ' window.');
    }
    if (sharedVerdict.cause === 'no-proof') {
      return result('failed', 'No usable sample/artifact-check proof in the ' + label + ' window.');
    }
    if (sharedVerdict.cause === 'threshold') {
      return result('failed', thresholds + ' threshold breach(es) in the ' + label + ' window.', { causes: [{ kind: 'threshold', text: thresholds + ' threshold breach(es)' }] });
    }
    // A window that ran the whole time with almost no unique DRAM traffic was
    // not stressing the GPU: it is INCONCLUSIVE about the setting, so it can
    // never be reported as a pass (a 20 GB/s / 50 W "soak" proves nothing).
    if (sharedVerdict.cause === 'load') {
      return result('failed', (stress.inconclusive ?? 'The workload was not stressing the GPU in the '
        + label + ' window.') + ' The step is not verified; the sweep steps back.', { causes: [{ kind: 'load-collapse', text: (Number(stress.bytesPerSec) / 1e9).toFixed(1) + ' GB/s below ' + (AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC / 1e9) + ' GB/s floor' }] });
    }
    if (sharedVerdict.cause === 'unmeasured-throughput') {
      return result('failed', 'unmeasured-throughput: No workload throughput evidence in the '
        + label + ' window; the step is not verified.', { causes: [{ kind: 'unmeasured-throughput' }] });
    }
    return result('passed', 'No new observed error or temperature event in the ' + label
      + ' window; no artifact was observed by the stress probe ('
      + windowCoverage(artifacts, elapsedMs) + ')'
      + (stress.measured ? ' · ' + stress.summary : '')
      + '. Visually observed corruption is outside this probe\'s coverage.');
  };

  const corePassing: number[] = [];
  /** Core value a ramp-ladder 60 s retest already proved: final validation
   *  must not re-walk it (B3: exactly one 60 s per unchanged tuple). */
  let rampProvenCore: number | null = null;
  let coreSessionId: string | null = null;
  let finalValidationFailed = false;
  /**
   * Set when the inherited-hang splice empties `corePassing`: the culprit was
   * the first ramp step, so stock core is the only value left to validate.
   * That validation still runs (it proves the device recovered), then the
   * sweep stops: no VRAM stage and no later stage may build a profile from a
   * sweep the device already hung in.
   */
  let firstStepHangMhz: number | null = null;
  const vramStagePlan = plan.stages.find((stage) => stage.stage === 'vram') ?? null;
  status.vramExcluded = vramStagePlan?.skipReason === 'excluded';
  const vramSteps = vramStagePlan && vramStagePlan.skipReason === null ? vramStagePlan.steps : [];
  const hasVramStage = vramSteps.length > 0;
  const validationRowBudget = vramValidationAttempts(vramSteps.length);

  const runCoreFinalValidation = async (retest = false): Promise<{
    verdict: 'passed' | 'failed' | 'aborted' | 'cancelled' | 'unverified';
    runId: string | null;
  }> => {
    if (corePassing.length === 0) return { verdict: 'failed', runId: null };
    // Highest passing step first, then up to two bounded step-downs.
    const candidates = [...corePassing].reverse().slice(0, 1 + AUTO_OC_FINAL_VALIDATION_STEP_DOWNS);
    if (rampProvenCore !== null && candidates[0] === rampProvenCore) {
      // The ramp ladder's passing 60 s retest already proved this exact
      // tuple: accept it in place, no duplicate validation window.
      winners.core = candidates[0];
      status.lastVerifiedMhz = candidates[0];
      status.validated = true;
      status.finalValidatedMhz = candidates[0];
      consecutiveFailures = 0;
      return { verdict: 'passed', runId: null };
    }
    for (let candidateIndex = 0; candidateIndex < candidates.length; candidateIndex += 1) {
      const value = candidates[candidateIndex];
      if (cancelled()) return { verdict: 'cancelled', runId: null };
      const row = status.steps.length;
      status.steps.push({
        stage: 'core', value, state: 'pending', finalValidation: true,
        label: retest ? 'Retest 60 s · core ' + formatStageValue('core', value) : undefined,
        tableLabel: retest ? 'Retest 60 s · core ' + formatStageValue('core', value) : undefined,
        chip: retest ? 'retest' : 'validation',
        chipValue: retest ? 'core ' + formatStageValue('core', value) : undefined,
      });
      status.activeIndex = row;
      setStep(row, { state: 'applying' });
      status.message = 'Applying core offset ' + formatStageValue('core', value) + ' for the final stability test…';
      emit();
      const journalError = await writeJournal({
        phase: 'applying', stage: 'core', target: value, lastVerifiedMhz: status.lastVerifiedMhz,
      });
      if (journalError !== null) {
        const detail = 'The sweep journal could not be written: ' + journalError;
        status.failure = { stage: 'core', at: value, outcome: 'journal', detail };
        setStep(row, { state: 'failed', outcome: 'failed', detail });
        fatalError = true;
        return { verdict: 'aborted', runId: null };
      }
      try {
        await api.applyControl('core', value);
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'core', at: value, outcome: 'apply', detail };
        setStep(row, { state: 'failed', outcome: 'failed', detail });
        fatalError = true;
        return { verdict: 'aborted', runId: null };
      }
      setStep(row, { state: 'soaking' });
      status.message = 'Testing the final stability test at ' + formatStageValue('core', value)
        + ' for ' + AUTO_OC_FINAL_VALIDATION_SEC + ' s…';
      emit();
      await api.journal({ phase: 'soaking', stage: 'core', target: value, lastVerifiedMhz: status.lastVerifiedMhz });

      if (hasVramStage) {
        // The final validation and the VRAM stage share ONE continuous
        // Stability session: reserve the VRAM steps + the one combined 60 s
        // validation up front, then window the same run.
        let sessionId: string | null = null;
        try {
          sessionId = await startSession(
            Math.min(900, AUTO_OC_FINAL_VALIDATION_SEC + vramSessionSeconds(vramSteps.length)),
            'The final stability test',
            // A tight probe cadence: this one session also hosts the VRAM steps.
            AUTO_OC_VRAM_PROBE_INTERVAL,
            // Not a fixed-tuple validation start (validation stays unset), but
            // this session hosts the 60 s final validation window.
            false,
            'autonomous',
          );
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          status.failure = { stage: 'core', at: value, outcome: 'session-start', detail };
          setStep(row, { state: 'failed', outcome: 'failed', detail });
          fatalError = true;
          // Not a safety abort: the validation never ran. Report it as a
          // stopped sweep with the start detail, never as a passed/held result.
          return { verdict: 'failed', runId: null };
        }
        const result = await runWindow(sessionId, AUTO_OC_FINAL_VALIDATION_SEC, 'final stability test');
        setStep(row, {
          tempC: result.tempC, vramTempC: result.vramTempC,
          outcome: result.outcome === 'passed' ? 'passed'
            : result.outcome === 'driver-fault' ? 'driver-fault' : 'failed',
          detail: result.detail, causes: result.causes, evidence: result.evidence,
          wheaCount: result.whea, tdrCount: result.tdr,
          artifactCount: result.artifactErrors,
          renderFault: result.renderFault ?? undefined,
          state: result.outcome === 'passed' ? 'passed' : result.outcome === 'unverified' ? 'unverified' : 'failed',
          hostNote: result.outcome === 'passed' && hostBenign(result),
        });
        if (result.outcome === 'passed') {
          consecutiveFailures = 0;
          winners.core = value;
          status.lastVerifiedMhz = value;
          status.validated = true;
          status.finalValidatedMhz = value;
          return { verdict: 'passed', runId: sessionId };
        }
        try { await api.cancelSoak(sessionId); } catch { /* already final */ }
        if (result.outcome === 'cancelled') return { verdict: 'cancelled', runId: null };
        // Policy A: a first TDR here steps down to the next previous passing
        // value for its own fresh 60 s window (the loop re-apply is the
        // recovery re-apply, and the new session re-baselines tdrCount).
        if (isTdrEvidence({ outcome: result.outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes })) {
          consecutiveFailures += 1;
          if (candidateIndex + 1 < candidates.length) {
            const copy = tdrRecoveryDetail('winner');
            setStep(row, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
            status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: copy };
            continue;
          }
          const prior = baseline.gpuFreqOffsetMhz;
          if (prior === null || !Number.isFinite(prior)) {
            const detail = AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL;
            status.abortReason = 'tdr: ' + detail;
            status.failure = { stage: 'core', at: value, outcome: 'tdr', detail };
            setStep(row, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
            return { verdict: 'aborted', runId: null };
          }
          const copy = tdrRecoveryDetail('presweep');
          setStep(row, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
          status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: copy };
          try {
            await api.journal({ phase: 'step-back', stage: 'core', target: prior, lastVerifiedMhz: status.lastVerifiedMhz });
            await api.applyControl('core', prior);
          } catch (error) {
            fatalError = true;
            const detail = error instanceof Error ? error.message : String(error);
            status.failure = { stage: 'core', at: value, outcome: 'tdr', detail };
            return { verdict: 'aborted', runId: null };
          }
          const retest = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The final stability test TDR recovery retest', true);
          if (isTdrEvidence({ outcome: retest.outcome, abortReason: retest.abortReason, tdrDelta: retest.tdr, causes: retest.causes })) {
            status.abortReason = 'tdr: ' + retest.detail;
            status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: retest.detail };
            return { verdict: 'aborted', runId: null };
          }
          if (retest.outcome === 'cancelled') return { verdict: 'cancelled', runId: null };
        if (hostInconclusive(retest)) {
          hostUnverified = true;
          return { verdict: 'unverified', runId: null };
        }
        if (hostBenignPass(retest)) {
          winners.core = prior;
          status.lastVerifiedMhz = prior;
          status.validated = true;
          status.finalValidatedMhz = prior;
          return { verdict: 'passed', runId: null };
        }
          if (retest.outcome === 'passed') {
            consecutiveFailures = 0;
            winners.core = prior;
            status.lastVerifiedMhz = prior;
            status.validated = true;
            status.finalValidatedMhz = prior;
            return { verdict: 'passed', runId: null };
          }
          return { verdict: 'failed', runId: null };
        }
        if (hostInconclusive(result)) {
          const note = hostNoteText(result);
          setStep(row, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage: 'core', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
          hostUnverified = true;
          return { verdict: 'unverified', runId: null };
        }
        if (hostBenignPass(result)) {
          const note = hostNoteText(result);
          setStep(row, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: (result.detail ? result.detail + ' ' : '') + 'Host note: ' + note });
          winners.core = value;
          status.lastVerifiedMhz = value;
          status.validated = true;
          status.finalValidatedMhz = value;
          return { verdict: 'passed', runId: sessionId };
        }
        if (result.outcome === 'aborted') {
          status.failure = { stage: 'core', at: value, outcome: 'aborted', detail: result.detail };
          return { verdict: 'aborted', runId: null };
        }
        if (result.outcome === 'thermal' || result.outcome === 'health') {
          status.abortReason = result.outcome + ': ' + result.detail;
          status.failure = { stage: 'core', at: value, outcome: result.outcome, detail: result.detail };
          return { verdict: 'aborted', runId: null };
        }
        consecutiveFailures += 1;
        status.failure = { stage: 'core', at: value, outcome: 'validation-failed', detail: result.detail };
        // A non-abort final failure steps down to the next previous passing step.
        continue;
      }

      let result: SoakWindowResult;
      try {
        // The ONE fixed-tuple validation start: one applied core value, one
        // purpose, nothing else hosted in the run.
        result = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The final stability test', true);
      } catch (error) {
        // A busy/refused session start is not a failed step: it is an absent
        // validation, and the sweep must restore rather than claim a result.
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'core', at: value, outcome: 'session-start', detail };
        setStep(row, { state: 'failed', outcome: 'failed', detail });
        fatalError = true;
        return { verdict: 'failed', runId: null };
      }
      setStep(row, {
        tempC: result.tempC, vramTempC: result.vramTempC,
        outcome: result.outcome, detail: result.detail, causes: result.causes,
        evidence: result.evidence,
        wheaCount: result.whea, tdrCount: result.tdr, artifactCount: result.artifact,
        renderFault: result.renderFault ?? undefined,
        state: result.outcome === 'passed' ? 'passed' : 'failed',
        hostNote: result.outcome === 'passed' && hostBenign(result),
      });
      if (result.outcome === 'passed') {
        consecutiveFailures = 0;
        winners.core = value;
        status.lastVerifiedMhz = value;
        status.validated = true;
        status.finalValidatedMhz = value;
        return { verdict: 'passed', runId: null };
      }
      if (result.outcome === 'cancelled') return { verdict: 'cancelled', runId: null };
      // A slow window (workload-hung/stalled) ends THIS validation row, not the
      // sweep: it falls through and the next step-down candidate gets its own
      // 60 s window.
      // Policy A: a first TDR in final validation steps down to the next
      // previous passing value and retests it for 60 s (the loop re-apply +
      // fresh soak re-baselines tdrCount). A second TDR falls through to the
      // abort block below.
      if (isTdrEvidence({ outcome: result.outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes })) {
        consecutiveFailures += 1;
        if (candidateIndex + 1 < candidates.length) {
          const copy = tdrRecoveryDetail('winner');
          setStep(row, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
          status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: copy };
          continue;
        }
        const prior = baseline.gpuFreqOffsetMhz;
        if (prior === null || !Number.isFinite(prior)) {
          const detail = AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL;
          status.abortReason = 'tdr: ' + detail;
          status.failure = { stage: 'core', at: value, outcome: 'tdr', detail };
          setStep(row, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
          return { verdict: 'aborted', runId: null };
        }
        const copy = tdrRecoveryDetail('presweep');
        setStep(row, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
        status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: copy };
        try {
          await api.journal({ phase: 'step-back', stage: 'core', target: prior, lastVerifiedMhz: status.lastVerifiedMhz });
          await api.applyControl('core', prior);
        } catch (error) {
          fatalError = true;
          const detail = error instanceof Error ? error.message : String(error);
          status.failure = { stage: 'core', at: value, outcome: 'tdr', detail };
          return { verdict: 'aborted', runId: null };
        }
        const retest = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The final stability test TDR recovery retest', true);
        if (isTdrEvidence({ outcome: retest.outcome, abortReason: retest.abortReason, tdrDelta: retest.tdr, causes: retest.causes })) {
          status.abortReason = 'tdr: ' + retest.detail;
          status.failure = { stage: 'core', at: value, outcome: 'tdr', detail: retest.detail };
          return { verdict: 'aborted', runId: null };
        }
        if (retest.outcome === 'cancelled') return { verdict: 'cancelled', runId: null };
        if (hostInconclusive(retest)) {
          hostUnverified = true;
          return { verdict: 'unverified', runId: null };
        }
        if (hostBenignPass(retest)) {
          winners.core = prior;
          status.lastVerifiedMhz = prior;
          status.validated = true;
          status.finalValidatedMhz = prior;
          return { verdict: 'passed', runId: null };
        }
        if (retest.outcome === 'passed') {
          consecutiveFailures = 0;
          winners.core = prior;
          status.lastVerifiedMhz = prior;
          status.validated = true;
          status.finalValidatedMhz = prior;
          return { verdict: 'passed', runId: null };
        }
        return { verdict: 'failed', runId: null };
      }
      // Host taxonomy: inconclusive STOPS the ladder (row unverified, no
      // step-down, pre-sweep tuple restored); benign keeps the candidate with
      // a note and never counts a failure.
      if (hostInconclusive(result)) {
        const note = hostNoteText(result);
        setStep(row, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
        status.failure = { stage: 'core', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
        hostUnverified = true;
        return { verdict: 'unverified', runId: null };
      }
      if (hostBenignPass(result)) {
        const note = hostNoteText(result);
        setStep(row, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: (result.detail ? result.detail + ' ' : '') + 'Host note: ' + note });
        winners.core = value;
        status.lastVerifiedMhz = value;
        status.validated = true;
        status.finalValidatedMhz = value;
        return { verdict: 'passed', runId: null };
      }
      // Classify by evidence: a soft reason (artifact/WHEA/thermal/slow) on
      // this validation fails THIS candidate and steps down; only a fatal
      // classification (generic abort, timeout, unavailable) aborts the sweep.
      // This is also the no-VRAM path (VRAM excluded or unsupported), so the
      // remaining tuple's validation steps down exactly like the combined one.
      const failedAction = classifyVramFailure({
        outcome: result.outcome, abortReason: result.abortReason,
        artifactDelta: result.artifact, wheaDelta: result.whea, tdrDelta: result.tdr,
        samples: result.samples, checks: result.checks, hostClass: result.hostClass,
      });
      if (failedAction === 'unverified') {
        const note = hostNoteText(result);
        setStep(row, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
        status.failure = { stage: 'core', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
        hostUnverified = true;
        return { verdict: 'unverified', runId: null };
      }
      if (failedAction === 'fatal') {
        status.abortReason = result.outcome + ': ' + result.detail;
        status.failure = { stage: 'core', at: value, outcome: result.outcome, detail: result.detail };
        return { verdict: 'aborted', runId: null };
      }
      consecutiveFailures += 1;
      status.failure = { stage: 'core', at: value, outcome: 'validation-failed', detail: result.detail };
      // A non-abort final failure steps down to the next previous passing step.
    }
    return { verdict: 'failed', runId: null };
  };

  const applyVram = async (value: number): Promise<number | null> => {
    await api.journal({ phase: 'applying', stage: 'vram', target: value, lastVerifiedMhz: status.lastVerifiedMhz });
    await api.applyControl('vram', value);
    // No read-back is UNVERIFIED, never "the requested value": echoing the
    // request would satisfy the caller's "did it move" guard and let an
    // unverified clock be reported as applied.
    const live = await api.readVram?.().catch(() => null) ?? null;
    return typeof live === 'number' && Number.isFinite(live) ? live : null;
  };

  /** Start the VRAM + combined-validation session from the planned windows. */
  const startVramSession = async (): Promise<string | null> => {
    const seconds = vramSessionSeconds(vramSteps.length, validationRowBudget);
    try {
      return await startSession(seconds, 'The stability session', AUTO_OC_VRAM_PROBE_INTERVAL);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      status.failure = { stage: 'vram', at: vramSteps[0] ?? 0, outcome: 'session-start', detail };
      status.message = detail;
      fatalError = true;
      return null;
    }
  };

  /**
   * VRAM steps, then the LAST GOOD value re-applied and ONE 60 s validation of
   * the whole tuple (PL + voltage + core + VRAM). No per-candidate 60 s
   * confirmations, so the last-good step is always re-tested.
   */
  const runVramStage = async (runId: string): Promise<boolean> => {
    if (!vramStagePlan) return true;
    if (vramStagePlan.skipReason) {
      status.vramStockMhz = vramStagePlan.current;
      status.vramEffectiveMhz = vramStagePlan.current;
      return true;
    }
    const stock = vramStagePlan.current;
    status.vramStockMhz = stock;
    status.vramEffectiveMhz = stock;
    if (!hasVramStage) {
      setStage('vram', {
        state: 'skipped',
        winner: stock,
        detail: vramStagePlan.skipDetail ?? 'No validated core step to extend.',
      });
      return true;
    }
    let winner = stock;
    let anyPassed = false;
    let vramSessionEnded = false;
    const vramStep = Number(vramStagePlan.stepSize ?? 0);
    let previousMem = typeof stock === 'number' && Number.isFinite(stock) ? stock : null;
    const vramCause = (window: CoreWindowResult): VramStepBackCause => {
      if (window.outcome === 'hung' || window.abortReason === 'workload-hung' || window.abortReason === 'workload-stalled') return 'workload-hung';
      if (window.abortReason === 'gpu-temperature'
        || (typeof window.tempC === 'number' && window.tempC > plan.abortTemperatureC)
        || window.outcome === 'thermal') return 'thermal';
      if (window.abortReason === 'tdr' || window.tdr > 0) return 'tdr';
      if (window.abortReason === 'artifact-error' || window.artifactErrors > 0) return 'artifact';
      if (window.abortReason === 'whea' || window.whea > 0) return 'whea';
      if (window.samples <= 0) return 'no-samples';
      if (window.thresholds > 0 || window.artifacts <= 0 || window.abortReason !== null) return 'health';
      return 'failed';
    };
    const allocationFailure = (window: CoreWindowResult): string | null =>
      (window.sharedVerdict?.allocationFailed ?? (window.allocationComplete === false))
        ? 'The VRAM workload did not reach its allocation target, so the clock is not verified.'
        : null;

    /** Put the chosen VRAM value back; the final validation runs on it. */
    const applyVramValue = async (value: number, requireReadback = false): Promise<boolean> => {
      try {
        await api.journal({ phase: 'step-back', stage: 'vram', target: value, lastVerifiedMhz: status.lastVerifiedMhz });
        await api.applyControl('vram', value);
        const live = api.readVram ? await api.readVram().catch(() => null) : null;
        if (requireReadback && (typeof live !== 'number' || !Number.isFinite(live))) {
          throw new Error('the VRAM read-back is unavailable');
        }
        if (typeof live === 'number' && Number.isFinite(live) && Math.abs(live - value) > 0.5) {
          throw new Error('the VRAM read-back was ' + live + ' MHz, not ' + value + ' MHz');
        }
        return true;
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'vram', at: value, outcome: 'step-back', detail };
        fatalError = true;
        return false;
      }
    };

    const applyCoreValue = async (value: number): Promise<boolean> => {
      try {
        await api.journal({ phase: 'step-back', stage: 'core', target: value, lastVerifiedMhz: status.lastVerifiedMhz });
        await api.applyControl('core', value);
        return true;
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'core', at: value, outcome: 'step-back', detail };
        status.message = 'The core step-back to ' + value + ' MHz did not verify: ' + detail;
        fatalError = true;
        return false;
      }
    };

    setStage('vram', { state: 'running', winner: stock, detail: null });
    let vramStopped: string | null = null;
    let vramBenignStop = false;
    let vramRecoveryPassed = false;
    let provenTuple: { core: number; vram: number } | null = null;
    const passing: number[] = [];
    /**
     * Attribute a tail hang to the row that was applied when the feed died.
     * The hung row leaves the good list, so the step-back target is the value
     * below it, never the hung setting itself.
     */
    const hangRow = (
      index: number,
      value: number,
      facts: {
        samples?: number | null; checks?: number | null; tempC?: number | null;
        vramTempC?: number | null; observedMhz?: number | null; elapsedMs?: number | null;
      },
    ): string => {
      const position = passing.indexOf(value);
      if (position >= 0) passing.splice(position, 1);
      const lastGood = passing.length > 0 ? passing[passing.length - 1] : (stock ?? 0);
      const headline = vramStepBackHeadline('workload-hung', value, lastGood, Number(facts.samples ?? 0), Number(facts.checks ?? 0));
      status.message = headline;
      setStep(index, {
        state: 'failed',
        tempC: facts.tempC ?? null,
        vramTempC: facts.vramTempC ?? null,
        detail: vramRowDetail(headline, { ...facts, checksPerSecond: checkRate(facts.checks, facts.elapsedMs) }),
        observedMemMhz: facts.observedMhz ?? null,
      });
      anyPassed = passing.length > 0;
      winner = anyPassed ? passing[passing.length - 1] : (stock ?? 0);
      return headline;
    };
    let carried: HangCarry | null = null;
    // The row whose window closed before the current one: a process fault that
    // landed between rows belongs to it, not to the setting just applied.
    let previousRow = -1;
    for (const value of vramSteps) {
      if (cancelled()) { cancelledByUser = true; return false; }
      const index = stepIndex('vram', value);
      status.activeIndex = index;
      setStep(index, { state: 'applying' });
      status.message = 'Applying VRAM ' + value + ' MHz…';
      emit();
      let effective: number | null = value;
      try {
        effective = await applyVram(value);
      } catch (error) {
        // The driver refused/read-back-failed THIS value: that is not proof
        // the sweep is dead. Step back to the last verified value (re-applied
        // and read-back-verified below) and validate the kept tuple; a
        // step-back that cannot be verified still fails fatal there.
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'vram', at: value, outcome: 'apply', detail };
        setStep(index, { state: 'failed', detail });
        vramStopped = detail;
        emit();
        break;
      }
      if (effective === null) {
        // The write was accepted but the clock cannot be read back: the row is
        // unverified, not applied, and the stage holds at the last good value.
        const detail = 'The VRAM read-back is unavailable, so VRAM ' + value + ' MHz is not verified.';
        status.failure = { stage: 'vram', at: value, outcome: 'unverified', detail };
        setStep(index, { state: 'unverified', detail });
        vramStopped = detail;
        emit();
        break;
      }
      const adjacentDelta = previousMem === null ? null : value - previousMem;
      const readbackTolerance = adjacentDelta !== null && adjacentDelta > 0 ? Math.min(0.5, adjacentDelta / 4) : 0.5;
      if (Math.abs(effective - value) > readbackTolerance
        || (adjacentDelta !== null && (adjacentDelta <= 0 || effective - previousMem! < adjacentDelta / 2))) {
        const detail = 'VRAM ' + value + ' MHz did not move the memory clock (still '
          + effective + ' MHz), so the step is not verified.';
        status.failure = { stage: 'vram', at: value, outcome: 'no-move', detail };
        setStep(index, { state: 'failed', detail, observedMemMhz: effective });
        vramStopped = detail;
        break;
      }
      setStep(index, { state: 'soaking', outcome: 'passed' });
      status.message = 'Testing VRAM ' + effective + ' MHz for ' + AUTO_OC_VRAM_SOAK_SEC + ' s…';
      emit();
      await api.journal({ phase: 'soaking', stage: 'vram', target: effective, lastVerifiedMhz: status.lastVerifiedMhz });
      await options.sleep(AUTO_OC_VRAM_SETTLE_SEC * 1000);
      const window = await runWindow(runId, AUTO_OC_VRAM_SOAK_SEC, 'VRAM', carried ?? undefined);
      if (window.sessionEnded === true) vramSessionEnded = true;
      if (window.inheritedFrom !== undefined) {
        const priorValue = carried ? carried.value : value;
        vramStopped = hangRow(window.inheritedFrom, priorValue, {
          samples: carried?.samples, checks: carried?.checks,
          tempC: carried?.tempC, vramTempC: carried?.vramTempC,
          observedMhz: carried?.observedMhz,
          elapsedMs: carried?.elapsedMs,
        });
        setStep(index, {
          state: 'skipped',
          detail: 'Not tested — the device stopped reporting under VRAM ' + priorValue + ' MHz.',
        });
        emit();
        break;
      }
      setStep(index, {
        tempC: window.tempC, vramTempC: window.vramTempC, observedMemMhz: window.memMhz,
        deltaMemMhz: window.memMhz !== null && stock !== null ? Math.round(window.memMhz - stock) : null,
        outcome: window.outcome === 'passed' ? 'passed' : 'failed',
        detail: window.detail, causes: window.causes, evidence: window.evidence,
        wheaCount: window.whea, tdrCount: window.tdr,
        artifactCount: window.artifactErrors,
        state: window.outcome === 'passed' ? 'passed' : window.outcome === 'unverified' ? 'unverified' : 'failed',
        hostNote: window.outcome === 'passed' && hostBenign(window),
      });
      if (window.outcome === 'driver-fault') {
        const blame = window.faultBeforeWindow && previousRow >= 0 ? previousRow : index;
        const blamedValue = Number(status.steps[blame]?.value ?? value);
        const position = passing.indexOf(blamedValue);
        if (position >= 0) passing.splice(position, 1);
        anyPassed = passing.length > 0;
        winner = anyPassed ? passing[passing.length - 1] : (stock ?? 0);
        if (blame !== index) {
          setStep(blame, {
            state: 'failed', outcome: 'driver-fault', detail: window.detail, causes: [{ kind: 'driver-fault' }],
            renderFault: window.renderFault ?? undefined,
          });
          setStep(index, {
            state: 'skipped',
            detail: 'Not tested — the WebView2 GPU/render process failed under VRAM '
              + blamedValue + ' MHz.',
          });
        } else {
          setStep(index, {
            state: 'failed', outcome: 'driver-fault', detail: window.detail, causes: [{ kind: 'driver-fault' }],
            renderFault: window.renderFault ?? undefined,
          });
        }
        status.failure = { stage: 'vram', at: blamedValue, outcome: 'driver-fault', detail: window.detail };
        status.message = window.detail;
        vramStopped = window.detail;
        emit();
        break;
      }
      if (window.outcome === 'cancelled') { cancelledByUser = true; return false; }
      // Bounded escalation ladder for a VRAM-stage TDR (shared consecutive-
      // failure counter with soft failures): 1st TDR -> VRAM one step back
      // to the last verified value + 60 s retest; 2nd consecutive failure
      // at that retest -> VRAM one additional step (or stock floor); 3rd ->
      // core one step back at the reduced VRAM. A passing retest resets
      // the counter; exhausting the ladder restores honestly (fatal).
      if (isTdrEvidence({ outcome: window.outcome, abortReason: window.abortReason, tdrDelta: window.tdr, causes: window.causes })) {
        consecutiveFailures += 1;
        const stockKnown = typeof stock === 'number' && Number.isFinite(stock) ? stock : null;
        if (stockKnown === null) {
          const detail = 'TDR occurred at VRAM ' + value + ' MHz; the recovery floor is unavailable, so the tuple cannot be verified.';
          status.abortReason = 'tdr: ' + detail;
          status.failure = { stage: 'vram', at: value, outcome: 'tdr', detail };
          setStep(index, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
          fatalError = true;
          return false;
        }
        const copy = 'TDR occurred at VRAM ' + value + ' MHz; recovery retests are pending.';
        setStep(index, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
        status.failure = { stage: 'vram', at: value, outcome: 'tdr', detail: copy };
        status.message = copy;
        emit();
        try { await api.cancelSoak(runId); } catch { /* already final */ }
        const corePlanForLadder = plan.stages.find((stage) => stage.stage === 'core') ?? null;
        const coreStepForLadder = Math.max(1, Number(corePlanForLadder?.stepSize ?? 25) || 25);
        const coreFloorForLadder = typeof baseline.gpuFreqOffsetMhz === 'number' && Number.isFinite(baseline.gpuFreqOffsetMhz)
          ? baseline.gpuFreqOffsetMhz : 0;
        let coreNow = typeof winners.core === 'number' && Number.isFinite(winners.core) ? winners.core : 0;
        const rungs = planEscalationLadder({
          primary: coreNow, primaryFloor: coreFloorForLadder, primaryStep: coreStepForLadder,
          vram: value, vramFloor: stockKnown, vramStep, vramAvailable: true,
        }).slice(1);
        let passedRung = false;
        let lastDetail = copy;
        let lastWasTdr = true;
        for (const [rungIndex, rung] of rungs.entries()) {
          const tuple = 'core ' + formatStageValue('core', rung.primary) + ', VRAM ' + (rung.vram ?? stockKnown) + ' MHz';
          const row = status.steps.length;
          status.steps.push({ stage: 'vram', value: rung.vram ?? stockKnown, state: 'pending', finalValidation: true,
            label: 'Recovery ' + (rungIndex + 1) + '/' + rungs.length + ' — ' + tuple,
            tableLabel: 'Recovery retest ' + (rungIndex + 1) + '/' + rungs.length + ' — ' + tuple,
            chip: 'retest', chipValue: tuple });
          status.activeIndex = row;
          status.activeStage = 'vram';
          status.message = 'Applying recovery tuple ' + tuple + '.';
          setStep(row, { state: 'applying' });
          if (cancelled()) { cancelledByUser = true; setStep(row, { state: 'skipped', detail: 'Cancelled before the recovery retest.' }); return false; }
          if (rung.vram !== null) {
            if (!await applyVramValue(rung.vram, true)) { setStep(row, { state: 'failed', detail: status.failure?.detail }); return false; }
            winner = rung.vram;
          }
          // A TDR can reset core even when this rung asks for the previous
          // value. applyControl's contract requires a verified read-back.
          if (!await applyCoreValue(rung.primary)) { setStep(row, { state: 'failed', detail: status.failure?.detail }); return false; }
          winners.core = rung.primary;
          coreNow = rung.primary;
          const liveVram = api.readVram ? await api.readVram().catch(() => null) : null;
          if (typeof liveVram !== 'number' || !Number.isFinite(liveVram) || Math.abs(liveVram - (rung.vram ?? stockKnown)) > 0.5) {
            const detail = 'The combined recovery tuple could not be verified after the core write.';
            status.failure = { stage: 'vram', at: rung.vram ?? stockKnown, outcome: 'unverified', detail };
            setStep(row, { state: 'unverified', detail });
            fatalError = true;
            return false;
          }
          let retest: SoakWindowResult;
          try {
            status.message = 'Testing recovery tuple ' + tuple + ' for 60 s.';
            setStep(row, { state: 'soaking' });
            retest = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The VRAM TDR recovery retest', true, undefined, true);
          } catch (error) {
            const detail = error instanceof Error ? error.message : String(error);
            status.abortReason = detail;
            status.failure = { stage: 'vram', at: rung.vram ?? stockKnown, outcome: 'error', detail };
            setStep(row, { state: 'failed', outcome: 'aborted', detail });
            fatalError = true;
            return false;
          }
          if (retest.outcome === 'cancelled') { cancelledByUser = true; setStep(row, { state: 'skipped', detail: retest.detail }); return false; }
          const retestBenign = hostBenignPass(retest);
          setStep(row, {
            state: retest.outcome === 'passed' || retestBenign ? 'passed' : hostInconclusive(retest) ? 'unverified' : 'failed',
            hostNote: retestBenign, outcome: retest.outcome,
            detail: retest.detail, causes: retest.causes, evidence: retest.evidence, tempC: retest.tempC,
            vramTempC: retest.vramTempC, wheaCount: retest.whea, tdrCount: retest.tdr, artifactCount: retest.artifact,
          });
          if (hostInconclusive(retest)) {
            const note = hostNoteText(retest);
            setStep(row, { state: 'unverified', causes: hostCauses(retest), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
            status.failure = { stage: 'vram', at: rung.vram ?? stockKnown, outcome: 'unverified', detail: 'Unverified: ' + note };
            hostUnverified = true;
            fatalError = true;
            return false;
          }
          if (retest.outcome === 'passed' || retestBenign) {
            consecutiveFailures = 0;
            vramRecoveryPassed = true;
            provenTuple = { core: coreNow, vram: winner ?? stockKnown };
            passedRung = true;
            if (rung.rung === 'primary-1') {
              // This 60 s IS the validation of the reduced tuple: accept it
              // here instead of duplicating the same 60 s in validation.
              const acceptedVram = winner ?? stockKnown;
              winners.vram = acceptedVram;
              status.vramEffectiveMhz = acceptedVram;
              status.vramValidated = acceptedVram > stockKnown + 1e-9;
              status.validated = true;
              status.finalValidatedMhz = winners.core ?? coreNow;
              const fmt = (num: number): string => (num > 0 ? '+' : '') + num + ' MHz';
              status.keptMessage = 'Kept: core ' + fmt(winners.core ?? coreNow) + ', VRAM ' + acceptedVram + ' MHz — validated 60 s.';
              status.message = status.keptMessage;
              setStage('vram', { state: acceptedVram > stockKnown + 1e-9 ? 'passed' : 'held', winner: acceptedVram, detail: status.keptMessage });
              return true;
            }
            break;
          }
          consecutiveFailures += 1;
          lastWasTdr = isTdrEvidence({ outcome: retest.outcome, abortReason: retest.abortReason, tdrDelta: retest.tdr, causes: retest.causes });
          lastDetail = retest.detail;
          status.failure = { stage: 'vram', at: rung.vram ?? stockKnown, outcome: lastWasTdr ? 'tdr' : retest.outcome, detail: tuple + ': ' + retest.detail };
        }
        if (!passedRung) {
          const detail = lastWasTdr
            ? 'TDR/device-removed occurred repeatedly and the recovery ladder is exhausted at the floor tuple; restoring the pre-sweep settings.'
            : lastDetail;
          status.abortReason = (lastWasTdr ? 'tdr: ' : '') + detail;
          status.failure = { stage: 'vram', at: status.steps[status.activeIndex]?.value ?? value, outcome: lastWasTdr ? 'tdr' : status.failure?.outcome ?? 'failed', detail: (status.steps[status.activeIndex]?.chipValue ?? '') + ': ' + detail };
          fatalError = true;
          return false;
        }
        vramStopped = 'TDR occurred at VRAM ' + value + ' MHz; a reduced combined tuple passed its recovery retest.';
        break;
      }
      if (hostInconclusive(window)) {
        const note = hostNoteText(window);
        setStep(index, { state: 'unverified', causes: hostCauses(window), detail: 'Unverified: ' + note + ' The VRAM ladder stops.' });
        status.failure = { stage: 'vram', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
        vramStopped = 'Unverified: ' + note + (anyPassed ? '; keeping the last passing VRAM rung.' : '; keeping the pre-sweep VRAM baseline (no passing rung).');
        status.message = vramStopped;
        break;
      }
      if (hostBenignPass(window) && window.outcome !== 'passed') {
        const note = hostNoteText(window);
        setStep(index, { state: 'passed', hostNote: true, causes: hostCauses(window), detail: 'Passed with a host note: ' + note });
        status.message = 'VRAM ' + value + ' MHz passed with a host note.';
        if (window.sessionEnded === true) { vramBenignStop = true; vramStopped = 'host note: ' + note; emit(); break; }
        if (typeof effective === 'number') {
          winner = effective;
          anyPassed = true;
          previousMem = effective;
          passing.push(effective);
        }
        emit();
        continue;
      }
      if (hostClassOfResult(window) === 'fatal' && window.outcome !== 'passed') {
        const note = hostNoteText(window);
        setStep(index, { causes: hostCauses(window), detail: 'Failed: ' + note });
        status.failure = { stage: 'vram', at: value, outcome: 'fatal', detail: note };
        status.abortReason = note;
        status.message = note;
        fatalError = true;
        return false;
      }
      if (window.outcome === 'aborted') {
        const detail = window.detail || 'The stability session could not start the VRAM window.';
        // Classify by the underlying reason/evidence, never by the session
        // simply ending: a mid-window end carrying a soft reason (or an
        // early-session-end cause) is THIS STEP failing - step back one step,
        // verify the revert by read-back, and retest the kept tuple for 60 s.
        // Only a session that never started, or a bare generic abort with no
        // attributable evidence, stays a named infrastructure stop.
        const action = classifyVramFailure({
          outcome: window.outcome, abortReason: window.abortReason,
          artifactDelta: window.artifactErrors, wheaDelta: window.whea, tdrDelta: window.tdr,
          thresholdDelta: window.thresholds, samples: window.samples, checks: window.artifacts,
          allocationComplete: window.allocationComplete, sessionEnded: window.sessionEnded,
          sessionStarted: window.sessionNeverStarted === true ? false : undefined,
          tempC: window.tempC, abortTemperatureC: plan.abortTemperatureC, causes: window.causes,
          hostClass: window.hostClass,
        });
        if (action === 'unverified') {
          const note = hostNoteText(window);
          setStep(index, { state: 'unverified', causes: hostCauses(window), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage: 'vram', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
          status.message = 'Unverified: ' + note;
          hostUnverified = true;
          fatalError = true;
          return false;
        }
        if (action === 'fatal') {
          status.abortReason = detail;
          status.failure = { stage: 'vram', at: value, outcome: window.outcome, detail };
          status.message = detail;
          setStep(index, { state: 'failed', detail });
          fatalError = true;
          return false;
        }
        const cause = vramCause(window);
        const lastGood = (anyPassed ? winner : stock) ?? 0;
        const headline = vramStepBackHeadline(cause, value, lastGood, window.samples, window.artifacts);
        status.failure = { stage: 'vram', at: value, outcome: window.outcome, detail };
        status.message = headline;
        setStep(index, {
          state: 'failed', causes: window.causes,
          detail: vramRowDetail(detail + ' ' + headline, {
            samples: window.samples, checks: window.artifacts,
            tempC: window.tempC, observedMhz: window.memMhz,
            checksPerSecond: checkRate(window.artifacts, window.elapsedMs),
          }),
          observedMemMhz: window.memMhz, evidence: window.evidence,
        });
        vramStopped = headline;
        emit();
        break;
      }
      const allocation = allocationFailure(window);
      if (allocation) {
        const lastGood = (anyPassed ? winner : stock) ?? 0;
        const headline = vramStepBackHeadline('allocation', value, lastGood);
        status.failure = { stage: 'vram', at: value, outcome: 'allocation', detail: allocation };
        status.message = headline;
        setStep(index, {
          state: 'failed', causes: [{ kind: 'allocation-incomplete' }],
          detail: vramRowDetail(headline, {
            samples: window.samples, checks: window.artifacts,
            tempC: window.tempC, observedMhz: window.memMhz,
            checksPerSecond: checkRate(window.artifacts, window.elapsedMs),
          }),
          observedMemMhz: window.memMhz,
        });
        vramStopped = headline;
        emit();
        break;
      }
      previousRow = index;
      if (window.outcome === 'passed') {
        winner = effective;
        anyPassed = true;
        previousMem = effective;
        passing.push(effective);
        carried = {
          index, value: effective,
          suspect: Number(window.staleMsAtEnd ?? 0) > TAIL_SUSPECT_MS,
          samples: window.samples, checks: window.artifacts,
          tempC: window.tempC, vramTempC: window.vramTempC ?? null,
          observedMhz: window.memMhz,
          elapsedMs: window.elapsedMs,
        };
        setStep(index, {
        state: 'passed',
        hostNote: hostBenign(window),
        detail: 'VRAM ' + effective + ' MHz passed the 8 s window; no artifact was observed by the stress probe ('
          + windowCoverage(window.artifacts, window.elapsedMs) + '). Visually observed corruption is outside this probe\'s coverage.'
          + (window.sysmanUnavailable ? ' ' + SYS_LANE_ADVISORY : '')
          + (hostBenign(window) ? ' Host note: ' + hostNoteText(window) + '.' : ''),
        evidence: window.evidence,
      });
        status.message = 'VRAM ' + effective + ' MHz passed.';
        emit();
        continue;
      }
      const cause = vramCause(window);
      const lastGood = (anyPassed ? winner : stock) ?? 0;
      const headline = vramStepBackHeadline(cause, value, lastGood, window.samples, window.artifacts);
      // Name the lane when the window's evidence came from a monitor, so the
      // row itself explains which lane was missing or faulted.
      const laneEvidence = /Sysman|WHEA|Display driver|not stressing the GPU|unmeasured-throughput/.test(window.detail)
        ? window.detail + ' ' : '';
      status.message = headline;
      setStep(index, {
        state: 'failed', causes: window.causes,
        detail: vramRowDetail(laneEvidence + headline, {
          samples: window.samples, checks: window.artifacts,
          tempC: window.tempC, observedMhz: window.memMhz,
          checksPerSecond: checkRate(window.artifacts, window.elapsedMs),
        }),
        observedMemMhz: window.memMhz,
        evidence: window.evidence,
      });
      vramStopped = headline;
      emit();
      break;
    }

    // A user cancel unwinds; every other end reverts to the last good value.
    // O1 wiring: a VRAM-stage failure that stopped the stage (and was not
    // already counted by the TDR ladder loop) enters combined validation
    // as the first consecutive failure of the chain.
    if (!vramRecoveryPassed && vramStopped !== null && !vramBenignStop) consecutiveFailures += 1;
    if (cancelledByUser) return false;
    const lastGood = typeof winner === 'number' && Number.isFinite(winner) ? winner : null;
    if (lastGood === null) {
      status.failure = { stage: 'vram', at: 0, outcome: 'unknown-value', detail: 'The live VRAM value is unknown, so no last-good value can be validated.' };
      fatalError = true;
      return false;
    }
    if (vramStopped !== null) {
      try { await api.cancelSoak(runId); } catch { /* drain below */ }
      await settleRecovery(runId, null);
    }
    if (!await applyVramValue(lastGood, true)) return false;
    status.vramEffectiveMhz = lastGood;
    winners.vram = lastGood;
    status.vramValidated = typeof stock === 'number' && lastGood > stock + 1e-9;
    if (!anyPassed) status.message = vramNoStepHeadline(stock ?? 0);
    setStage('vram', {
      state: lastGood !== null && stock !== null && lastGood > stock + 1e-9 ? 'passed' : 'held',
      winner: lastGood,
      detail: vramStopped ?? (lastGood === stock ? 'Stock VRAM kept.' : 'VRAM ' + lastGood + ' MHz kept.'),
    });

    // Up to five 60 s validation rows: top, VRAM step-down, core step-down,
    // both step-down, and the confirmation of whichever candidate passes.
    // Each candidate and the confirmation is a full 60 s window.
    const core = typeof winners.core === 'number' ? winners.core : 0;
    const coreStagePlan = plan.stages.find((stage) => stage.stage === 'core') ?? null;
    const coreStep = Math.max(1, Number(coreStagePlan?.stepSize ?? 25) || 25);
    const coreFloor = typeof baseline.gpuFreqOffsetMhz === 'number' && Number.isFinite(baseline.gpuFreqOffsetMhz)
      ? baseline.gpuFreqOffsetMhz : 0;
    const vramStepSize = Math.max(1, Number(vramStagePlan?.stepSize ?? 25) || 25);
    const vramFloor = typeof stock === 'number' ? stock : 0;
    // Escalation ladder: top -> VRAM-1 -> VRAM-2 -> primary-1 (floors
    // respected by the planner). Any failure kind (soft or TDR) advances
    // one rung; the chain counter carries a VRAM-stage failure into this
    // loop and resets on a passing 60 s retest.
    const ladder = planEscalationLadder({
      primary: core, primaryFloor: coreFloor, primaryStep: coreStep,
      vram: lastGood, vramFloor, vramStep: vramStepSize, vramAvailable: true,
    });
    const candidates: Array<{ c: number; v: number; cause: 'top' | 'vram' | 'core' | 'both' }> = ladder.map((rung) => ({
      c: rung.primary,
      v: rung.vram ?? lastGood,
      cause: rung.rung === 'top' ? 'top' : rung.rung.startsWith('vram') ? 'vram' : 'both',
    }));
    const candidateLimit = Math.max(1, Math.min(4, validationRowBudget - 1));
    const list = candidates.slice(0, candidateLimit);
    if (provenTuple !== null && list[0] && list[0].c === provenTuple.core && list[0].v === provenTuple.vram) {
      // The ladder retest already proved this exact tuple for 60 s: accept
      // it in place instead of duplicating the identical validation top.
      winners.core = list[0].c;
      winners.vram = list[0].v;
      status.vramEffectiveMhz = list[0].v;
      status.validated = true;
      status.finalValidatedMhz = list[0].c;
      status.keptMessage = 'Kept: core ' + (list[0].c > 0 ? '+' : '') + list[0].c + ' MHz, VRAM ' + list[0].v + ' MHz — validated 60 s.';
      status.message = status.keptMessage;
      setStage('vram', { state: list[0].v > vramFloor ? 'passed' : 'held', winner: list[0].v, detail: status.message });
      return true;
    }
    let rowsLeft = validationRowBudget;
    let lastDetail = '';
    let currentCore = core;
    let currentVram = lastGood;
    let validationRunId: string | null = null;
    let freshValidation = false;

    // The VRAM session belongs to the stage. Cancel it and give every
    // validation row its own live 60 s + margin session; a terminal stage run
    // must never be polled for the combined window.
    try { await api.cancelSoak(runId); } catch { /* already final */ }

    const ensureValidationSession = async (): Promise<string | null> => {
      if (validationRunId) {
        try { await api.cancelSoak(validationRunId); } catch { /* already final */ }
      }
      try {
        // The combined core+VRAM validation sessions (60 s windows) run autonomous.
        validationRunId = await startSession(vramValidationSessionSeconds(), 'The stability session', undefined, false, 'autonomous');
        freshValidation = true;
        return validationRunId;
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage: 'core', at: currentCore, outcome: 'session-start', detail };
        status.keptMessage = detail;
        status.message = detail;
        fatalError = true;
        return null;
      }
    };

    const applyCandidate = async (candidateCore: number, candidateVram: number): Promise<boolean> => {
      if (candidateCore !== currentCore) {
        if (!await applyCoreValue(candidateCore)) return false;
        currentCore = candidateCore;
      }
      if (candidateVram !== currentVram) {
        if (!await applyVramValue(candidateVram)) return false;
        currentVram = candidateVram;
      }
      return true;
    };

    const fmtCore = (value: number): string => (value > 0 ? '+' : '') + value + ' MHz';
    const runValidationRow = async (
      candidateCore: number, candidateVram: number, first: boolean,
    ): Promise<CoreWindowResult | null> => {
      const session = await ensureValidationSession();
      if (!session) return null;
      const tuple = 'core ' + fmtCore(candidateCore) + ' / VRAM ' + candidateVram + ' MHz';
      const row = status.steps.length;
      status.steps.push({
        stage: 'core', value: candidateCore, state: 'pending', finalValidation: true,
        label: tuple,
        tableLabel: 'Validation 60 s · (' + tuple + ')',
        chip: 'validation',
        chipValue: tuple,
      });
      status.activeStage = 'core';
      status.activeIndex = row;
      setStep(row, { state: 'soaking' });
      status.message = first
        ? 'Testing the full tuning (' + tuple + ') for 60 s…'
        : 'Retesting ' + candidateVram + ' MHz with the full tuning for 60 s.';
      emit();
      await api.journal({ phase: 'soaking', stage: 'core', target: candidateCore, lastVerifiedMhz: status.lastVerifiedMhz });
      const result = await runWindow(session, AUTO_OC_FINAL_VALIDATION_SEC, 'final stability test');
      setStep(row, {
        tempC: result.tempC, vramTempC: result.vramTempC,
        outcome: result.outcome === 'passed' ? 'passed'
          : result.outcome === 'driver-fault' ? 'driver-fault' : 'failed',
        detail: result.detail, causes: result.causes, evidence: result.evidence,
        wheaCount: result.whea, tdrCount: result.tdr,
        artifactCount: result.artifactErrors,
        renderFault: result.renderFault ?? undefined,
        state: result.outcome === 'passed' ? 'passed' : result.outcome === 'unverified' ? 'unverified' : 'failed',
        hostNote: result.outcome === 'passed' && hostBenign(result),
      });
      return result;
    };

    // The global consecutiveFailures counter carries the VRAM-stage failure
    // (incremented once at stage exit below) into this loop; ladder passes
    // reset it. No local shadow counter.
    try {
      for (let index = 0; index < list.length; index += 1) {
        if (rowsLeft <= 0) break;
        if (index > 0 && rowsLeft < 2) break;
        const candidate = list[index];
        if (!await applyCandidate(candidate.c, candidate.v)) return false;
        const result = await runValidationRow(candidate.c, candidate.v, index === 0);
        if (!result) return false;
        rowsLeft -= 1;
        if (result.outcome === 'cancelled') { cancelledByUser = true; return false; }
        if (result.outcome === 'driver-fault' && result.faultBeforeWindow) {
          const failedRow = status.steps.length - 1;
          const blamed = status.steps[failedRow - 1];
          if (failedRow > 0) setStep(failedRow - 1, {
            state: 'failed', outcome: 'driver-fault', detail: result.detail, causes: result.causes ?? [{ kind: 'driver-fault' }],
            renderFault: result.renderFault ?? undefined,
          });
          setStep(failedRow, {
            state: 'skipped',
            detail: 'Not tested — the WebView2 GPU/render process failed under '
              + (blamed?.label ?? 'the previous row') + '.',
          });
        }
        // Escalation ladder: a TDR at any rung steps down to the next
        // ladder tuple (VRAM, then VRAM again, then primary); exhausting
        // the ladder at the floor tuple restores honestly.
        if (isTdrEvidence({ outcome: result.outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes })) {
          consecutiveFailures += 1;
          const failedRow = status.steps.length - 1;
          if (index + 1 < list.length) {
            const next = list[index + 1];
            const copy = consecutiveFailures <= 1
              ? tdrRecoveryDetail('winner')
              : 'TDR/device-removed occurred again; escalating the recovery ladder to core ' + fmtCore(next.c) + ' / VRAM ' + next.v + ' MHz and retesting.';
            setStep(failedRow, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
            status.failure = { stage: 'core', at: candidate.c, outcome: 'tdr', detail: copy };
            lastDetail = copy;
            status.message = copy;
            emit();
            continue;
          }
          const detail = AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL;
          status.abortReason = 'tdr: ' + detail;
          status.failure = { stage: 'core', at: candidate.c, outcome: 'tdr', detail };
          setStep(failedRow, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
          status.keptMessage = detail;
          status.message = detail;
          fatalError = true;
          return false;
        }
        if (hostInconclusive(result)) {
          const note = hostNoteText(result);
          setStep(status.steps.length - 1, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage: 'core', at: candidate.c, outcome: 'unverified', detail: 'Unverified: ' + note };
          hostUnverified = true;
          fatalError = true;
          return false;
        }
        if (hostBenignPass(result)) {
          // A benign window is not a failure: keep this tuple with a visible
          // note, and never count a consecutive failure for it.
          const note = hostNoteText(result);
          winners.core = candidate.c;
          winners.vram = candidate.v;
          status.vramEffectiveMhz = candidate.v;
          status.validated = true;
          status.finalValidatedMhz = candidate.c;
          status.keptMessage = 'Kept: core ' + fmtCore(candidate.c) + ', VRAM ' + candidate.v
            + ' MHz — validated 60 s (host note: ' + note + ').';
          status.message = status.keptMessage;
          setStep(status.steps.length - 1, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: (result.detail ? result.detail + ' ' : '') + 'Host note: ' + note });
          setStage('vram', { state: candidate.v > vramFloor ? 'passed' : 'held', winner: candidate.v, detail: status.message });
          emit();
          return true;
        }
        if (result.outcome !== 'passed') {
          consecutiveFailures += 1;
          lastDetail = result.detail;
          // Classify by evidence, not by the session having ended: a soft
          // reason (or an inconclusive zero-proof window) on a zero-counter
          // terminal steps the tuple down; only a never-started session or a
          // bare generic abort with no attributable evidence is infrastructure.
          const action = classifyVramFailure({
            outcome: result.outcome, abortReason: result.abortReason,
            artifactDelta: result.artifactErrors, wheaDelta: result.whea, tdrDelta: result.tdr,
            thresholdDelta: result.thresholds, driverFaultDelta: result.outcome === 'driver-fault' ? 1 : 0,
            samples: result.samples, checks: result.artifacts,
            allocationComplete: result.allocationComplete, sessionEnded: result.sessionEnded,
            sessionStarted: result.sessionNeverStarted === true ? false : undefined,
            tempC: result.tempC, abortTemperatureC: plan.abortTemperatureC, causes: result.causes,
            hostClass: result.hostClass,
          });
          if (action === 'unverified') {
            const note = hostNoteText(result);
            setStep(status.steps.length - 1, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
            status.failure = { stage: 'core', at: candidate.c, outcome: 'unverified', detail: 'Unverified: ' + note };
            hostUnverified = true;
            fatalError = true;
            return false;
          }
          if (action === 'fatal') {
            status.keptMessage = 'The 60 s validation could not run — ' + result.detail
              + ' Restoring the pre-sweep settings; no profile saved.';
            status.message = status.keptMessage;
            fatalError = true;
            return false;
          }
          status.message = 'Validation failed at core ' + fmtCore(candidate.c)
            + ' / VRAM ' + candidate.v + ' MHz — stepping back.';
          emit();
          continue;
        }
        if (index === 0) {
          consecutiveFailures = 0;
          winners.core = candidate.c;
          winners.vram = candidate.v;
          status.vramEffectiveMhz = candidate.v;
          status.validated = true;
          status.finalValidatedMhz = candidate.c;
          status.keptMessage = 'Kept: core ' + fmtCore(candidate.c) + ', VRAM ' + candidate.v
            + ' MHz — validated 60 s.' + (vramStopped ? ' ' + vramStopped : '');
          status.message = status.keptMessage;
          setStage('vram', { state: candidate.v > vramFloor ? 'passed' : 'held', winner: candidate.v, detail: status.message });
          emit();
          return true;
        }
        // A step-down candidate that survived its single 60 s validation is
        // the kept tuple. There is no second window on the same tuple.
        consecutiveFailures = 0;
        winners.core = candidate.c;
        winners.vram = candidate.v;
        status.vramEffectiveMhz = candidate.v;
        status.validated = true;
        status.finalValidatedMhz = candidate.c;
        const kept = 'core ' + fmtCore(candidate.c) + ', VRAM ' + candidate.v + ' MHz';
        status.keptMessage = 'Kept: ' + kept + ' — validated 60 s.';
        status.message = status.keptMessage;
        setStage('vram', { state: candidate.v > vramFloor ? 'passed' : 'held', winner: candidate.v, detail: status.message });
        emit();
        return true;
      }
      status.failure = {
        stage: 'core', at: currentCore, outcome: 'validation-failed',
        detail: lastDetail || 'No tuning tuple held for 60 s.',
      };
      status.keptMessage = 'No tuning tuple held for 60 s — restoring the pre-sweep settings; no profile saved.';
      status.message = status.keptMessage;
      fatalError = true;
      return false;
    } finally {
      if (freshValidation && validationRunId) {
        try { await api.cancelSoak(validationRunId); } catch { /* already final */ }
      }
    }

  };

  // PL and voltage share ONE short window (product decision: <=5 s total,
  // not 15 s each). They are applied back to back, then the single window
  // covers both; a failure steps both back to their pre-sweep live values and
  // the sweep continues to core.
  const plPlan = plan.stages.find((entry) => entry.stage === 'pl') ?? null;
  const voltPlan = plan.stages.find((entry) => entry.stage === 'voltage') ?? null;
  const combinedHandled = new Set<AutoOcStageName>();
  const runPlVoltageBlock = async (): Promise<boolean> => {
    /** Stages that already spent their single zero-check retest. */
    const retestedStages = new Set<AutoOcStageName>();
    /**
     * One retest of a window that completed with samples but ZERO artifact
     * checks. That window measured nothing, so it is the one inconclusive
     * outcome a single retest can resolve; the retest is its own visible row
     * and the first row keeps its verdict. The retest verdict only counts when
     * its own window advanced sampleCount (fresh evidence, not a stale
     * snapshot), and any second zero-check falls through to the normal
     * inconclusive -> abort path.
     *
     * A retest is a NEW bounded run of the same stage/value, not a window on
     * the previous run: a PL/voltage window is a standalone terminal Stability
     * run, so it has no samples left to window once it has completed. Do not
     * "fix" this into a shared session.
     */
    const retestZeroCheckWindow = async (
      stage: AutoOcStageName, value: number, soakSeconds: number,
    ): Promise<SoakWindowResult> => {
      const index = status.steps.length;
      // The audit table falls back to STAGE_LABEL[stage] (plus "· final"), so
      // without its own tableLabel the retest shares the caption of the row it
      // retests: two identical "Power limit / 150 W" lines, one Failed and one
      // Passed. The caption is the row's label verbatim.
      const label = 'Retest ' + soakSeconds + ' s · ' + stageLabel(stage) + ' ' + formatStageValue(stage, value);
      status.steps.push({
        stage, value, state: 'pending',
        label,
        tableLabel: label,
        chip: 'retest',
        chipValue: stageLabel(stage) + ' ' + formatStageValue(stage, value),
      });
      status.activeIndex = index;
      setStep(index, { state: 'soaking' });
      status.message = 'Retesting ' + stageLabel(stage) + ' ' + formatStageValue(stage, value)
        + ' for ' + soakSeconds + ' s — the first window produced no artifact check.';
      emit();
      // The pause only lets the previous run's native slot settle. The
      // retest's freshness comes from the NEW run's own counters (checked
      // below with samples/checks), never from this sleep.
      await options.sleep(pollMs);
      await api.journal({ phase: 'soaking', stage, target: value, lastVerifiedMhz: status.lastVerifiedMhz });
      const retest = await soak(soakSeconds, 'The ' + stageLabel(stage) + ' retest window');
      const passed = retest.outcome === 'passed' && retest.samples > 0 && retest.checks > 0;
      const outcome: AutoOcSoakOutcome = passed ? 'passed'
        : retest.outcome === 'passed' ? 'unavailable' : retest.outcome;
      setStep(index, {
        tempC: retest.tempC, vramTempC: retest.vramTempC,
        outcome, causes: outcome === retest.outcome ? retest.causes : [{ kind: 'other', text: 'no fresh sample/artifact-check evidence' }],
        detail: outcome === retest.outcome ? retest.detail
          : retest.detail + ' The retest produced no fresh sample/artifact-check evidence.',
        evidence: retest.evidence,
        wheaCount: retest.whea, tdrCount: retest.tdr, artifactCount: retest.artifact,
        renderFault: retest.renderFault ?? undefined,
        state: passed ? 'passed' : 'failed',
      });
      return outcome === retest.outcome ? retest : { ...retest, outcome };
    };

    // PL and voltage each get their OWN short window. PL runs first to the
    // driver-accepted maximum; voltage follows and can never share its soak.
    for (const stage of ['pl', 'voltage'] as const) {
      const stagePlan = stage === 'pl' ? plPlan : voltPlan;
      if (!stagePlan || stagePlan.skipReason !== null || stagePlan.steps.length === 0) continue;
      const value = stagePlan.steps[0];
      const index = stepIndex(stage, value);
      combinedHandled.add(stage);
      status.activeStage = stage;
      status.activeIndex = index;
      setStage(stage, { state: 'running', winner: stagePlan.current ?? null, detail: null });
      setStep(index, { state: 'applying' });
      status.message = 'Applying ' + stageLabel(stage) + ' ' + formatStageValue(stage, value) + '…';
      emit();
      const journalError = await writeJournal({
        phase: 'applying', stage, target: value, lastVerifiedMhz: status.lastVerifiedMhz,
      });
      if (journalError !== null) {
        const detail = 'The sweep journal could not be written: ' + journalError;
        status.failure = { stage, at: value, outcome: 'journal', detail };
        setStep(index, { state: 'failed', outcome: 'failed', detail });
        winners[stage] = stagePlan.current;
        setStage(stage, {
          state: 'held', winner: stagePlan.current ?? null,
          detail: 'Journal write failed; the live value was kept.',
        });
        continue;
      }
      try {
        await api.applyControl(stage, value);
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        status.failure = { stage, at: value, outcome: 'apply', detail };
        setStep(index, { state: 'failed', outcome: 'failed', detail });
        winners[stage] = stagePlan.current;
        setStage(stage, { state: 'held', winner: stagePlan.current ?? null, detail: 'Apply failed; the live value was kept.' });
        continue;
      }
      setStep(index, { state: 'soaking' });
      const soakSeconds = Math.min(5, Math.max(1, Number(stagePlan.soakSeconds) || AUTO_OC_PL_VOLT_SOAK_SEC));
      status.message = 'Testing ' + stageLabel(stage) + ' ' + formatStageValue(stage, value)
        + ' for ' + soakSeconds + ' s…';
      emit();
      await api.journal({ phase: 'soaking', stage, target: value, lastVerifiedMhz: status.lastVerifiedMhz });
      const first = await soak(soakSeconds, 'The ' + stageLabel(stage) + ' window');
      setStep(index, {
        tempC: first.tempC, vramTempC: first.vramTempC,
        outcome: first.outcome, detail: first.detail, causes: first.causes,
        evidence: first.evidence,
        wheaCount: first.whea, tdrCount: first.tdr, artifactCount: first.artifact,
        renderFault: first.renderFault ?? undefined,
        state: first.outcome === 'passed' ? 'passed' : 'failed',
      });
      // Zero artifact checks is "not measured", not "failed": retry the same
      // window once. thermal / tdr / whea / artifact / aborted / timeout /
      // no-workload / cancelled are final and never retried. A driver-fault is
      // never retried either, but it stays step-local for the sweep: the stage
      // steps back and the sweep continues.
      // Host taxonomy: an inconclusive window stops the ladder and restores;
      // a benign one is a pass with a recorded note and no failure counted.
      // TDR evidence keeps its own recovery policy.
      const firstTdr = isTdrEvidence({ outcome: first.outcome, abortReason: first.abortReason, tdrDelta: first.tdr, causes: first.causes });
      if (!firstTdr && hostInconclusive(first)) {
        const note = hostNoteText(first);
        setStep(index, { state: 'unverified', causes: hostCauses(first), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
        status.failure = { stage, at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
        setStage(stage, { state: 'failed', winner: stagePlan.current ?? null, detail: 'Unverified: ' + note });
        hostUnverified = true;
        fatalError = true;
        return false;
      }
      if (!firstTdr && hostBenignPass(first)) {
        const note = hostNoteText(first);
        setStep(index, { state: 'passed', hostNote: true, causes: hostCauses(first), detail: 'Passed with a host note: ' + note });
        winners[stage] = value;
        setStage(stage, { state: 'passed', winner: value, detail: 'Host note: ' + note });
        status.message = stageLabel(stage) + ' ' + formatStageValue(stage, value) + ' passed with a host note.';
        emit();
        continue;
      }
      let result = first;
      if (first.outcome === 'unavailable' && first.samples > 0 && first.checks <= 0
        && !retestedStages.has(stage)) {
        retestedStages.add(stage);
        result = await retestZeroCheckWindow(stage, value, soakSeconds);
        if (hostInconclusive(result)) {
          const note = hostNoteText(result);
          setStep(status.steps.length - 1, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage, at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
          setStage(stage, { state: 'failed', winner: stagePlan.current ?? null, detail: 'Unverified: ' + note });
          hostUnverified = true;
          fatalError = true;
          return false;
        }
        if (hostBenignPass(result)) {
          const note = hostNoteText(result);
          setStep(status.steps.length - 1, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: 'Passed with a host note: ' + note });
          winners[stage] = value;
          setStage(stage, { state: 'passed', winner: value, detail: 'Host note: ' + note });
          continue;
        }
      }
      if (result.outcome === 'passed') {
        winners[stage] = value;
        setStage(stage, { state: 'passed', winner: value });
        status.message = stageLabel(stage) + ' ' + formatStageValue(stage, value) + ' passed.';
        emit();
        continue;
      }
      if (result.outcome === 'cancelled') {
        cancelledByUser = true;
        setStage(stage, { state: 'held', winner: stagePlan.current ?? null });
        return false;
      }
      // PL/voltage have a single target, so their ladder is one rung: a TDR
      // steps this stage back to its pre-sweep value, re-applies it (existing
      // read-back in applyControl), and retests it on a FRESH 60 s soak. A
      // TDR at that retest exhausts this stage's ladder and hard-stops.
      if (isTdrEvidence({ outcome: result.outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes })) {
        consecutiveFailures += 1;
        const prior = stagePlan.current;
        if (prior === null || !Number.isFinite(prior)) {
          const detail = AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL;
          status.abortReason = 'tdr: ' + detail;
          status.failure = { stage, at: value, outcome: 'tdr', detail };
          setStep(index, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
          aborted = true;
          setStage(stage, { state: 'failed', winner: null });
          return false;
        }
        const copy = tdrRecoveryDetail('presweep');
        setStep(index, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
        status.failure = { stage, at: value, outcome: 'tdr', detail: copy };
        try {
          await api.journal({ phase: 'step-back', stage, target: prior, lastVerifiedMhz: status.lastVerifiedMhz });
          await api.applyControl(stage, prior);
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          status.abortReason = 'tdr: ' + detail;
          status.failure = { stage, at: value, outcome: 'tdr', detail };
          aborted = true;
          setStage(stage, { state: 'failed', winner: prior });
          return false;
        }
        winners[stage] = prior;
        const retest = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The ' + stageLabel(stage) + ' TDR recovery retest', true);
        if (isTdrEvidence({ outcome: retest.outcome, abortReason: retest.abortReason, tdrDelta: retest.tdr, causes: retest.causes })) {
          status.abortReason = 'tdr: ' + retest.detail;
          status.failure = { stage, at: value, outcome: 'tdr', detail: retest.detail };
          aborted = true;
          setStage(stage, { state: 'failed', winner: prior });
          return false;
        }
        if (retest.outcome === 'cancelled') {
          cancelledByUser = true;
          setStage(stage, { state: 'held', winner: prior });
          return false;
        }
        if (hostInconclusive(retest)) {
          const note = hostNoteText(retest);
          setStep(index, { state: 'unverified', causes: hostCauses(retest), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage, at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
          setStage(stage, { state: 'failed', winner: prior, detail: 'Unverified: ' + note });
          hostUnverified = true;
          fatalError = true;
          return false;
        }
        if (hostBenignPass(retest)) {
          setStage(stage, { state: 'held', winner: prior, detail: 'Host note: ' + hostNoteText(retest) });
          continue;
        }
        // Passed or non-TDR failed: existing step-down already happened (the
        // stage sits at its pre-sweep value); the sweep continues. A passing
        // retest resets the consecutive-failure chain for the next stage.
        if (retest.outcome === 'passed') consecutiveFailures = 0; else consecutiveFailures += 1;
        setStage(stage, { state: 'held', winner: prior, detail: retest.outcome === 'passed' ? copy : retest.detail });
        continue;
      }
      if (hostClassOfResult(result) === 'fatal') {
        const note = hostNoteText(result);
        status.abortReason = 'fatal: ' + note;
        status.failure = { stage, at: value, outcome: 'fatal', detail: note };
        setStep(index, { causes: hostCauses(result), detail: 'Failed: ' + note });
        aborted = true;
        setStage(stage, { state: 'failed', winner: stagePlan.current ?? null });
        return false;
      }
      // A slow window is step-local here too: it ends the PL/voltage step, the
      // stage steps back to its pre-sweep value, and the sweep continues.
      if (isAutoOcAbortOutcome(result.outcome) && !isAutoOcSlowWindowOutcome(result.outcome)) {
        status.abortReason = result.outcome + ': ' + result.detail;
        status.failure = { stage, at: value, outcome: result.outcome, detail: result.detail };
        aborted = true;
        setStage(stage, { state: 'failed', winner: stagePlan.current ?? null });
        return false;
      }
      consecutiveFailures += 1;
      status.failure = { stage, at: value, outcome: result.outcome, detail: result.detail };
      if (stagePlan.current !== null && Number.isFinite(stagePlan.current)) {
        try {
          await api.journal({ phase: 'step-back', stage, target: stagePlan.current, lastVerifiedMhz: status.lastVerifiedMhz });
          await api.applyControl(stage, stagePlan.current);
          winners[stage] = stagePlan.current;
        } catch (error) {
          fatalError = true;
          status.failure = { stage, at: value, outcome: 'step-back', detail: error instanceof Error ? error.message : String(error) };
          setStage(stage, { state: 'failed', winner: stagePlan.current });
          return false;
        }
      }
      setStage(stage, { state: 'held', winner: stagePlan.current ?? null, detail: result.detail });
    }
    return !fatalError;
  };

  /**
   * The first ramp step was the culprit and the 60 s stock-core validation
   * just passed. End the sweep honestly: the core axis is held at stock, the
   * VRAM stage is skipped, and no later stage or profile may run. The stage is
   * `held` (the axis was reverted to its pre-sweep value, like a PL/voltage
   * step-back), not `passed` — a device hang must not read as a normal finish.
   * The `workload-hung` row and the final `failed` phase/message carry the
   * hang itself.
   */
  const stopAfterFirstStepHang = (hangAt: number): void => {
    const blamed = stageLabel('core') + ' ' + formatStageValue('core', hangAt);
    setStage('core', {
      state: 'held',
      winner: 0,
      detail: 'Stock core was validated for ' + AUTO_OC_FINAL_VALIDATION_SEC
        + ' s after the device stopped reporting under ' + blamed + '.',
    });
    setStage('vram', {
      state: 'skipped',
      winner: null,
      detail: 'Not run — the device stopped reporting under ' + blamed
        + ', so the sweep ended after the stock-core validation.',
    });
    endedEarly = true;
  };

  /**
   * The explicit crash-recovery retest: re-apply the ONE previously verified
   * tuple and run the SAME 60 s final validation a sweep ends with. It reuses
   * the journal-before-apply rule, the validation session and the row/state
   * bookkeeping; it never plans a sweep and never writes VRAM (the verified
   * summary records no VRAM clock). Always returns true so the stage loop is
   * skipped for this run.
   */
  const runRetest = async (): Promise<boolean> => {
    if (!retest) return false;
    const value = retest.coreMhz;
    const curve = retest.vfCurve && retest.vfCurve.length >= 2 ? retest.vfCurve : null;
    /** Leave every non-retested stage terminal: the retest plan carries no
     *  other stage, so the progress tray must never end with a pending one. */
    const finishRetestStages = (): void => {
      for (const stage of ['pl', 'voltage', 'vram'] as const) {
        setStage(stage, { state: 'skipped', detail: 'Not part of the retest.' });
      }
    };
    if (!curve) {
      // Core retest: the existing final validation owns the apply, journal,
      // 60 s window and the TDR step-down ladder.
      corePassing.push(value);
      const validation = await runCoreFinalValidation(true);
      if (validation.verdict === 'passed') {
        setStage('core', { state: 'passed', winner: status.finalValidatedMhz ?? value });
      } else if (validation.verdict === 'cancelled') {
        cancelledByUser = true;
        setStage('core', { state: 'held', winner: value });
      } else {
        if (validation.verdict === 'aborted') aborted = true;
        else finalValidationFailed = true;
        setStage('core', { state: 'failed', winner: value });
      }
      finishRetestStages();
      return true;
    }
    // VF retest: the verified curve is the tuple under test. The host hook
    // journals its restore target before writing it; ONE 60 s validation
    // window follows on the live tuple.
    const row = status.steps.length;
    status.steps.push({
      stage: 'core', value, state: 'pending', finalValidation: true,
      label: 'Retest 60 s · verified VF curve',
      tableLabel: 'Retest 60 s · verified VF curve',
      chip: 'retest', chipValue: 'VF curve',
    });
    status.activeIndex = row;
    status.activeStage = 'core';
    setStep(row, { state: 'applying' });
    status.message = 'Re-applying the verified VF curve…';
    emit();
    try {
      if (!api.applyVerifiedCurve) throw new Error('This host cannot re-apply a verified VF curve.');
      await api.applyVerifiedCurve(curve);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      status.failure = { stage: 'core', at: value, outcome: 'apply', detail };
      setStep(row, { state: 'failed', outcome: 'failed', detail });
      fatalError = true;
      return true;
    }
    setStep(row, { state: 'soaking' });
    status.message = 'Testing the last verified settings for ' + AUTO_OC_FINAL_VALIDATION_SEC + ' s…';
    emit();
    let result: SoakWindowResult;
    try {
      result = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The final stability test', true);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      status.failure = { stage: 'core', at: value, outcome: 'session-start', detail };
      setStep(row, { state: 'failed', outcome: 'failed', detail });
      fatalError = true;
      return true;
    }
    setStep(row, {
      tempC: result.tempC, vramTempC: result.vramTempC,
      outcome: result.outcome, detail: result.detail, causes: result.causes,
      evidence: result.evidence,
      wheaCount: result.whea, tdrCount: result.tdr, artifactCount: result.artifact,
      renderFault: result.renderFault ?? undefined,
      state: result.outcome === 'passed' ? 'passed' : hostInconclusive(result) ? 'unverified' : 'failed',
    });
    if (hostInconclusive(result)) {
      const note = hostNoteText(result);
      setStep(row, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
      status.failure = { stage: 'core', at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
      hostUnverified = true;
      finalValidationFailed = true;
      setStage('core', { state: 'failed', winner: value });
      finishRetestStages();
      return true;
    }
    if (hostBenignPass(result)) {
      const note = hostNoteText(result);
      setStep(row, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: (result.detail ? result.detail + ' ' : '') + 'Host note: ' + note });
      winners.core = value;
      status.lastVerifiedMhz = value;
      status.validated = true;
      status.finalValidatedMhz = value;
      status.keptMessage = 'The verified VF curve remains live; the host reported a benign condition (' + note + '). No profile was saved.';
      setStage('core', { state: 'passed', winner: value });
      finishRetestStages();
      return true;
    }
    if (result.outcome === 'passed') {
      consecutiveFailures = 0;
      winners.core = value;
      status.lastVerifiedMhz = value;
      status.validated = true;
      status.finalValidatedMhz = value;
      // The curve is the kept result; no core-offset profile is offered for it.
      status.keptMessage = 'The verified VF curve held the 60 s validation and remains live. No profile was saved.';
      setStage('core', { state: 'passed', winner: value });
    } else if (result.outcome === 'cancelled') {
      cancelledByUser = true;
      setStage('core', { state: 'held', winner: value });
    } else {
      finalValidationFailed = true;
      // Name the failure itself, never a bare 'failed' with no detail.
      status.failure = { stage: 'core', at: value, outcome: result.outcome, detail: result.detail };
      setStage('core', { state: 'failed', winner: value });
    }
    finishRetestStages();
    return true;
  };

  try {
    // A deferred result must stay LIVE after the run, so its mode is promoted
    // up front: the finalization then never touches the mode again. A failure
    // still restores the pre-sweep mode with the rest of the tuple.
    if (deferred) await api.setMode('advanced');
    // An explicit retest never enters the stage loop: it re-applies the one
    // verified tuple and lets the existing final validation judge it.
    const retestRan = await runRetest();
    const plVoltBlocked = retestRan || !(await runPlVoltageBlock());
    if (!plVoltBlocked) for (const stagePlan of plan.stages) {
      const stage = stagePlan.stage;
      if (stagePlan.skipReason) { setStage(stage, { state: 'skipped', detail: stagePlan.skipDetail }); continue; }
      if (combinedHandled.has(stage)) continue;
      // VRAM runs only after a passing core final validation, on the same
      // continuous session as that validation.
      if (stage === 'vram') continue;
      status.activeStage = stage;
      const seeded = winners[stage];
      // Display-unit last-good value; null when the live value is unknown (the
      // profile then omits the control instead of writing a guess).
      let winner: number | null = typeof seeded === 'number' && Number.isFinite(seeded) ? seeded : null;
      setStage(stage, { state: 'running', winner: stage === 'core' ? 0 : winner, detail: null });
      let stageFailed = false;
      if (stage === 'core') {
        // ONE continuous session for the whole ramp: every step windows the
        // same run, so no step can start a second Stability run while the
        // previous terminal status is still occupying the native slot.
        const seconds = Math.min(
          900,
          stagePlan.steps.length * (stagePlan.soakSeconds + 10) + 60,
        );
        try {
          coreSessionId = await startSession(seconds, 'The core ramp');
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          status.failure = { stage, at: stagePlan.steps[0] ?? 0, outcome: 'session-start', detail };
          setStage(stage, { state: 'failed', winner });
          fatalError = true;
          break;
        }
      }

      let carried: HangCarry | null = null;
      let previousRow = -1;
      for (const value of stagePlan.steps) {
        if (cancelled()) { cancelledByUser = true; break; }
        const index = stepIndex(stage, value);
        status.activeIndex = index;
        setStep(index, { state: 'applying' });
        status.message = 'Applying ' + stageLabel(stage) + ' ' + formatStageValue(stage, value) + '…';
        emit();
        const journalError = await writeJournal({
          phase: 'applying', stage, target: value, lastVerifiedMhz: status.lastVerifiedMhz,
        });
        if (journalError !== null) {
          const detail = 'The sweep journal could not be written: ' + journalError;
          status.failure = { stage, at: value, outcome: 'journal', detail };
          setStep(index, { state: 'failed', outcome: 'failed', detail });
          stageFailed = true;
          break;
        }
        try {
          await api.applyControl(stage, value);
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          status.failure = { stage, at: value, outcome: 'apply', detail };
          setStep(index, { state: 'failed', outcome: 'failed', detail });
          stageFailed = true;
          break;
        }
        setStep(index, { state: 'soaking' });
        status.message = 'Testing ' + stageLabel(stage) + ' ' + formatStageValue(stage, value)
          + ' for ' + stagePlan.soakSeconds + ' s…';
        emit();
        await api.journal({ phase: 'soaking', stage, target: value, lastVerifiedMhz: status.lastVerifiedMhz });
        const windowResult: CoreWindowResult | null = stage === 'core' && coreSessionId
          ? await runWindow(coreSessionId, stagePlan.soakSeconds, 'core ' + value, carried ?? undefined)
          : null;
        // Fallback standalone windows: core steps are 20 s
        // (AUTO_OC_CORE_SOAK_SEC) and run autonomous (the runtime picks the
        // subset schedule by duration); PL/voltage windows reach autonomous
        // through the central startSession default.
        const result = windowResult
          ?? await soak(stagePlan.soakSeconds, undefined, false, stage === 'core' ? 'autonomous' : undefined);
        // The feed died under the value that was live when it stalled. THIS
        // window never saw a fresh sample, so it cannot own the hang: the row
        // that was applied when the device stopped reporting is the culprit,
        // exactly like the VRAM stage's inherited hang.
        if (stage === 'core' && windowResult && windowResult.inheritedFrom !== undefined) {
          const blamedIndex = windowResult.inheritedFrom;
          const blamedValue = Number(status.steps[blamedIndex]?.value ?? value);
          const blamed = stageLabel(stage) + ' ' + formatStageValue(stage, blamedValue);
          // A value the device stopped reporting under is not a proven-good
          // value: it leaves the passing list (exactly like the VRAM stage's
          // hangRow), so the step-back target is the value BELOW it.
          const position = corePassing.indexOf(blamedValue);
          if (position >= 0) corePassing.splice(position, 1);
          if (corePassing.length === 0) {
            // The culprit was the first step, so the target is stock core; it
            // still gets the 60 s validation (the VRAM stage's stock fallback),
            // but the sweep ends there instead of continuing into VRAM.
            firstStepHangMhz = blamedValue;
            corePassing.push(0);
          }
          winner = corePassing[corePassing.length - 1];
          const detail = 'Device hang suspected at ' + blamed
            + ' — the device stopped reporting under it' + hangFacts(carried) + '.';
          status.failure = { stage, at: blamedValue, outcome: 'workload-hung', detail };
          status.message = detail;
          setStep(blamedIndex, { state: 'failed', outcome: 'workload-hung', detail });
          setStep(index, {
            state: 'skipped',
            detail: 'Not tested — the device stopped reporting under ' + blamed + '.',
          });
          stageFailed = true;
          emit();
          break;
        }
        // Window results map onto the soak vocabulary so the abort rule
        // (TDR/WHEA/artifact/thermal) applies to the ramp too.
        const raw = String(result.outcome);
        let outcome: AutoOcSoakOutcome;
        if (stage !== 'core') {
          outcome = raw as AutoOcSoakOutcome;
        } else if (raw === 'hung') {
          outcome = 'workload-hung';
        } else if (raw === 'thermal') {
          outcome = 'thermal-abort';
        } else if (raw === 'health') {
          outcome = Number(result.tdr ?? 0) > 0
              ? 'tdr'
              : Number(result.whea ?? 0) > 0 ? 'whea' : 'artifact';
        } else if (raw === 'unverified') {
          // A host-inconclusive window is never a pass and never a hardware
          // failure: it stops the ladder through hostClass below.
          outcome = 'unavailable';
        } else {
          outcome = raw as AutoOcSoakOutcome;
        }
        setStep(index, {
          tempC: result.tempC, vramTempC: result.vramTempC, outcome,
          detail: result.detail, causes: result.causes,
          evidence: result.evidence,
          wheaCount: result.whea,
          tdrCount: result.tdr,
          artifactCount: 'artifactErrors' in result ? result.artifactErrors : result.artifact,
          state: outcome === 'passed' ? 'passed' : hostInconclusive(result) ? 'unverified' : 'failed',
          hostNote: outcome === 'passed' && hostBenign(result),
        });
        if (outcome === 'driver-fault' && windowResult) {
          // Step the axis back to the last verified value, then the normal
          // 60 s validation (or the VRAM stage) proves the kept tuple.
          const blame = windowResult.faultBeforeWindow && previousRow >= 0 ? previousRow : index;
          const blamedValue = Number(status.steps[blame]?.value ?? value);
          const position = corePassing.indexOf(blamedValue);
          if (position >= 0) corePassing.splice(position, 1);
          winner = corePassing.length > 0 ? corePassing[corePassing.length - 1] : null;
          if (blame !== index) {
            setStep(blame, {
              state: 'failed', outcome: 'driver-fault', detail: result.detail, causes: result.causes ?? [{ kind: 'driver-fault' }],
              renderFault: windowResult.renderFault ?? undefined,
            });
            setStep(index, {
              state: 'skipped',
              detail: 'Not tested — the WebView2 GPU/render process failed under '
                + stageLabel(stage) + ' ' + formatStageValue(stage, blamedValue) + '.',
            });
          } else {
            setStep(index, {
              state: 'failed', outcome: 'driver-fault', detail: result.detail, causes: result.causes ?? [{ kind: 'driver-fault' }],
              renderFault: windowResult.renderFault ?? undefined,
            });
          }
          status.failure = { stage, at: blamedValue, outcome: 'driver-fault', detail: result.detail };
          status.message = result.detail;
          stageFailed = true;
          emit();
          break;
        }
        if (!isTdrEvidence({ outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes }) && hostInconclusive(result)) {
          const note = hostNoteText(result);
          setStep(index, { state: 'unverified', causes: hostCauses(result), detail: 'Unverified: ' + note + ' The ladder stops; the pre-sweep settings are restored.' });
          status.failure = { stage, at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
          setStage(stage, { state: 'failed', winner, detail: 'Unverified: ' + note });
          hostUnverified = true;
          fatalError = true;
          stageFailed = true;
          break;
        }
        if (hostBenignPass(result)) {
          const note = hostNoteText(result);
          setStep(index, { state: 'passed', hostNote: true, causes: hostCauses(result), detail: 'Passed with a host note: ' + note });
          winner = value;
          winners[stage] = value;
          if (stage === 'core') {
            status.lastVerifiedMhz = value;
            if (!corePassing.includes(value)) corePassing.push(value);
          }
          previousRow = index;
          setStage(stage, { winner: stage === 'core' ? value : winner });
          status.message = stageLabel(stage) + ' ' + formatStageValue(stage, value) + ' passed with a host note.';
          emit();
          continue;
        }
        if (outcome === 'passed') {
          winner = value;
          winners[stage] = value;
          if (windowResult) {
            carried = {
              index, value,
              suspect: Number(windowResult.staleMsAtEnd ?? 0) > TAIL_SUSPECT_MS,
              samples: windowResult.samples,
              checks: windowResult.artifacts,
              tempC: windowResult.tempC,
              vramTempC: windowResult.vramTempC ?? null,
              observedMhz: windowResult.memMhz,
            };
          }
          if (stage === 'core') {
            status.lastVerifiedMhz = value;
            corePassing.push(value);
          }
          previousRow = index;
          setStage(stage, { winner: stage === 'core' ? value : winner });
          status.message = stageLabel(stage) + ' ' + formatStageValue(stage, value) + ' passed.';
          emit();
          continue;
        }
        if (outcome === 'cancelled') { cancelledByUser = true; break; }
        status.failure = { stage, at: value, outcome, detail: result.detail };
        // Bounded escalation ladder (pre-VRAM: primary axis first, VRAM is
        // still untouched/stock so it is never stepped below stock here):
        // a TDR steps back to the last passing value (or the proven
        // pre-sweep baseline on the first step), re-applies it, and
        // retests 60 s. A consecutive failure (TDR or soft) at that retest
        // advances to the next lower passing value (floor: baseline), up
        // to three retests. PL/voltage have a single target, so their
        // ladder is the one proven prior value. Exhaustion aborts+restores.
        if (isTdrEvidence({ outcome, abortReason: result.abortReason, tdrDelta: result.tdr, causes: result.causes })) {
          consecutiveFailures += 1;
          const hasWinner = stage === 'core' && corePassing.length > 0;
          const firstPrior = hasWinner ? corePassing[corePassing.length - 1]
            : stage === 'core' ? baseline.gpuFreqOffsetMhz : winner;
          if (firstPrior === null || firstPrior === undefined || !Number.isFinite(firstPrior)) {
            const detail = AUTO_OC_TDR_BASELINE_UNSTABLE_DETAIL;
            status.abortReason = 'tdr: ' + detail;
            status.failure = { stage, at: value, outcome: 'tdr', detail };
            setStep(index, { outcome: 'tdr', detail, causes: [{ kind: 'tdr' }] });
            aborted = true;
            stageFailed = true;
            break;
          }
          const copy = tdrRecoveryDetail(hasWinner ? 'winner' : 'presweep');
          setStep(index, { outcome: 'tdr', detail: copy, causes: [{ kind: 'tdr' }] });
          status.failure = { stage, at: value, outcome: 'tdr', detail: copy };
          status.message = copy;
          emit();
          if (coreSessionId) {
            try { await api.cancelSoak(coreSessionId); } catch { /* already final */ }
            coreSessionId = null;
          }
          const ladderTargets: number[] = stage === 'core'
            ? [...corePassing].reverse().concat(
              typeof baseline.gpuFreqOffsetMhz === 'number' && Number.isFinite(baseline.gpuFreqOffsetMhz)
                && !corePassing.includes(baseline.gpuFreqOffsetMhz) ? [baseline.gpuFreqOffsetMhz] : [])
            : [firstPrior];
          let recoveredTarget: number | null = null;
          let lastRetest: SoakWindowResult | null = null;
          let applyFailed = false;
          for (const target of ladderTargets.slice(0, 3)) {
            let retest: SoakWindowResult;
            try {
              await api.journal({ phase: 'step-back', stage, target, lastVerifiedMhz: status.lastVerifiedMhz });
              await api.applyControl(stage, target);
              retest = await soak(AUTO_OC_FINAL_VALIDATION_SEC, 'The core TDR recovery retest', true);
            } catch (error) {
              const detail = error instanceof Error ? error.message : String(error);
              status.abortReason = 'tdr: ' + detail;
              status.failure = { stage, at: value, outcome: 'tdr', detail };
              aborted = true;
              applyFailed = true;
              break;
            }
            if (retest.outcome === 'cancelled') { cancelledByUser = true; break; }
            if (hostInconclusive(retest)) { lastRetest = retest; break; }
            if (hostBenignPass(retest)) { recoveredTarget = target; rampProvenCore = target; break; }
            if (retest.outcome === 'passed') { recoveredTarget = target; rampProvenCore = target; consecutiveFailures = 0; break; }
            lastRetest = retest;
            consecutiveFailures += 1;
            const failedIndex = corePassing.indexOf(target);
            if (failedIndex >= 0) corePassing.splice(failedIndex, 1);
          }
          if (applyFailed || cancelledByUser) { stageFailed = true; break; }
          if (hostInconclusive(lastRetest)) {
            const note = hostNoteText(lastRetest);
            status.failure = { stage, at: value, outcome: 'unverified', detail: 'Unverified: ' + note };
            hostUnverified = true;
            aborted = true;
            stageFailed = true;
            break;
          }
          if (recoveredTarget === null) {
            const lastWasTdr = lastRetest !== null && isTdrEvidence({ outcome: lastRetest.outcome, abortReason: lastRetest.abortReason, tdrDelta: lastRetest.tdr, causes: lastRetest.causes });
            const detail = lastRetest ? lastRetest.detail : copy;
            status.abortReason = (lastWasTdr ? 'tdr: ' : '') + detail;
            status.failure = { stage, at: value, outcome: lastWasTdr ? 'tdr' : (lastRetest?.outcome ?? 'tdr'), detail };
            aborted = true;
            stageFailed = true;
            break;
          }
          winner = recoveredTarget;
          winners[stage] = recoveredTarget;
          if (stage === 'core') {
            status.lastVerifiedMhz = recoveredTarget;
            if (!corePassing.includes(recoveredTarget)) corePassing.push(recoveredTarget);
          }
          stageFailed = true;
          break;
        }
        if (hostClassOfResult(result) === 'fatal') {
          const note = hostNoteText(result);
          status.abortReason = 'fatal: ' + note;
          status.failure = { stage, at: value, outcome: 'fatal', detail: note };
          aborted = true;
          stageFailed = true;
          break;
        }
        if (isAutoOcAbortOutcome(outcome)) {
          // A soft health stop ends THIS step, not the sweep: the last passing
          // value goes to the 60 s validation. Hard ends (driver-fault, a
          // refused session start, a failed restore) still abort and restore.
          // TDR/device-removed stays fatal. A slow window - the native
          // 'workload-hung'/'workload-stalled' stop or the renderer's stale-feed
          // watchdog - is step-local here and in the standalone soaks (see
          // isAutoOcSlowWindowOutcome): one slow window never kills the sweep.
          const softStepEnd = isAutoOcSoftStepOutcome(outcome)
            && (windowResult === null || windowResult.sessionEnded === true);
          if (!softStepEnd) {
            status.abortReason = result.outcome + ': ' + result.detail;
            aborted = true;
          }
        }
        consecutiveFailures += 1;
        stageFailed = true;
        break;
      }
      if (coreSessionId) {
        try { await api.cancelSoak(coreSessionId); } catch { /* already final */ }
        coreSessionId = null;
      }
      if (cancelledByUser || aborted) {
        // The stage row must leave "Running" before the sweep unwinds.
        setStage(stage, { state: cancelledByUser ? 'held' : 'failed', winner });
        break;
      }

      if (stage === 'core') {
        if (corePassing.length === 0) {
          setStage(stage, { state: 'failed', winner });
          status.message = 'No core step passed; no final stability test is possible.';
          endedEarly = true;
          break;
        }
        // A failed core step retests the reverted core value for 60 s before
        // the VRAM stage continues. The final combined validation still runs
        // after VRAM, so this is one retest per distinct core tuple.
        if (stageFailed && hasVramStage) {
          const retest = await runCoreFinalValidation(true);
          if (retest.verdict === 'cancelled') {
            cancelledByUser = true;
            setStage(stage, { state: 'held', winner });
            break;
          }
          if (retest.verdict === 'aborted') {
            aborted = true;
            setStage(stage, { state: 'failed', winner });
            break;
          }
          if (retest.verdict === 'failed' || retest.verdict === 'unverified') {
            // An inconclusive window is not a failure to step down from: the
            // ladder already stopped inside the validation.
            if (retest.runId) { try { await api.cancelSoak(retest.runId); } catch { /* already final */ } }
            finalValidationFailed = true;
            setStage(stage, { state: 'failed', winner });
            break;
          }
          // The retest reserved a shared retest/validation session and handed
          // back its run id. Both hosts refuse a second active run, so it must
          // be released HERE, before the VRAM stage starts a session of its own
          // - otherwise the VRAM start fails with "already active" and the
          // sweep dies for no visible reason. cancelSoak is idempotent on an
          // already-final run, so the first-step-hang stop below is covered too.
          if (retest.runId) {
            try { await api.cancelSoak(retest.runId); } catch { /* already final */ }
          }
          if (firstStepHangMhz !== null) {
            // The stock-core retest passed, so the device recovered under
            // stock. End the sweep: the shared retest session was released
            // above, and the VRAM stage must not run off a sweep that already hung.
            stopAfterFirstStepHang(firstStepHangMhz);
            break;
          }
        }
        // With a VRAM stage, the run ends with ONE 60 s validation of the
        // whole tuple after the VRAM steps; there is no separate core 60 s.
        if (hasVramStage) {
          const session = await startVramSession();
          if (!session) break;
          const vramOk = await runVramStage(session);
          try { await api.cancelSoak(session); } catch { /* already final */ }
          if (!vramOk) {
            setStage(stage, { state: 'failed', winner });
            break;
          }
          setStage(stage, { state: 'passed', winner: winners.core ?? winner });
          continue;
        }
        const validation = await runCoreFinalValidation();
        if (validation.verdict === 'cancelled') {
          cancelledByUser = true;
          setStage(stage, { state: 'held', winner });
          break;
        }
        if (validation.verdict === 'aborted') {
          aborted = true;
          setStage(stage, { state: 'failed', winner });
          break;
        }
        if (validation.verdict === 'failed' || validation.verdict === 'unverified') {
          finalValidationFailed = true;
          setStage(stage, { state: 'failed', winner });
          break;
        }
        if (firstStepHangMhz !== null) {
          // Stock core was validated on its own 60 s run; stop here.
          stopAfterFirstStepHang(firstStepHangMhz);
          break;
        }
        setStage(stage, { state: 'passed', winner: winners.core ?? winner });
        continue;
      }

      if (stageFailed) {
        // Step back to the last verified value of THIS stage, then continue to
        // the next stage (PL, voltage) or end the sweep (core).
        status.message = winner === null
          ? 'No verified ' + stageLabel(stage) + ' value to step back to.'
          : 'Stepping back ' + stageLabel(stage) + ' to ' + formatStageValue(stage, winner) + '…';
        emit();
        let stepBackDetail: string | null = null;
        let stepBackFailed = false;
        if (winner === null) {
          stepBackDetail = 'The live ' + stageLabel(stage) + ' value is unknown; nothing was re-applied.';
        } else {
          try {
            await api.journal({ phase: 'step-back', stage, target: winner, lastVerifiedMhz: status.lastVerifiedMhz });
            await api.applyControl(stage, winner);
          } catch (error) {
            // Fail closed: the GPU may still hold the failed value, so the
            // sweep cannot continue (or save a "verified" profile) from here.
            stepBackFailed = true;
            fatalError = true;
            stepBackDetail = 'Step-back failed: ' + (error instanceof Error ? error.message : String(error));
            status.failure = {
              stage, at: status.failure?.at ?? winner, outcome: status.failure?.outcome ?? 'apply',
              detail: status.failure?.detail ?? stepBackDetail,
            };
          }
        }
        const endsSweep = stepBackFailed;
        if (endsSweep) endedEarly = true;
        setStage(stage, {
          state: endsSweep ? 'failed' : 'held',
          winner,
          detail: stepBackDetail ?? status.stages.find((result) => result.stage === stage)?.detail ?? null,
        });
        if (endsSweep) break;
        continue;
      }
      setStage(stage, { state: 'passed', winner });
    }
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    const failedStage = status.activeStage;
    status.failure = {
      stage: failedStage ?? 'core',
      at: status.steps[status.activeIndex]?.value ?? 0,
      outcome: 'error',
      detail,
    };
    fatalError = true;
    // The active row must leave "Running" before the sweep unwinds.
    if (failedStage) setStage(failedStage, { state: 'failed' });
    if (status.activeIndex >= 0) setStep(status.activeIndex, { state: 'failed', detail });
    if (status.phase === 'running') status.phase = 'failed';
  } finally {
    // An inconclusive host window is never a validated tuning: drop any claim
    // an earlier rung may have set before the ladder stopped.
    if (hostUnverified) {
      status.validated = false;
      status.finalValidatedMhz = null;
      status.keptMessage = null;
    }
    const pendingVram = status.stages.find((stage) => stage.stage === 'vram' && stage.state === 'pending');
    if (pendingVram) {
      pendingVram.state = 'skipped';
      pendingVram.detail = 'No validated core step was available for the VRAM stage.';
    }
    const improved = plan.stages.some((stagePlan) => {
      const winner = winners[stagePlan.stage];
      const seeded = stagePlan.stage === 'core' ? 0 : stagePlan.current;
      return typeof winner === 'number' && Number.isFinite(winner)
        && typeof seeded === 'number' && Number.isFinite(seeded)
        && Math.abs(winner - seeded) > 1e-9;
    });
    const vramChanged = hasVramStage && typeof winners.vram === 'number'
      && typeof vramStagePlan?.current === 'number'
      && Math.abs(winners.vram - vramStagePlan.current) > 1e-9;
    const tuned = improved || vramChanged;
    const coreHasSteps = plan.stages.some((stagePlan) => stagePlan.stage === 'core'
      && stagePlan.skipReason === null && stagePlan.steps.length > 0);
    // A retest is judged by its 60 s validation alone: it re-applies a known
    // tuple, so "improved" cannot be the success rule (a 0 MHz verified tuple
    // is legitimate) and the profile it offers is exactly the validated tuple.
    const success = !cancelledByUser && !aborted && !fatalError && !finalValidationFailed && !endedEarly
      && (retest ? status.validated : tuned && (!coreHasSteps || status.validated));
    let finalized = false;
    let applied = false;
    // The tuned tuple stays LIVE at the end of the run: the immediate path's
    // applied profile, or a deferred validated result. The restore below runs
    // only when nothing was kept. Never exposed on the status.
    let keptLive = false;

    const retestVfLive = !!retest?.vfCurve && retest.vfCurve.length >= 2;
    if (success && deferred && retestVfLive) {
      // A VF retest has no core-offset profile to offer: the curve IS the
      // result and it is already live. A curve-less profile fly-in would let
      // the next boot undo the retest, so the journal is cleared here and the
      // outcome is reported as validated-live instead.
      status.phase = 'completed';
      status.ocMode = 'advanced';
      status.resultReady = false;
      status.journalCleared = await clearJournalWithRetry();
      status.cleanupPending = !status.journalCleared;
      status.message = (status.keptMessage ?? 'The verified VF curve held the 60 s validation and remains live.')
        + (status.journalCleared ? ''
          : ' The recovery journal could not be cleared; the next boot may restore the pre-retest curve.');
      finalized = true;
      keptLive = true;
      emit();
    } else if (success && deferred) {
      // Deferred: the tuple is validated and live, but deliberately NOT
      // saved or activated. The mode was promoted at run start, so it is
      // never touched here; the journal stays on disk for the fly-in.
      status.phase = 'completed';
      status.profile = buildAutoOcProfile(plan, winners);
      status.resultReady = true;
      status.ocMode = 'advanced';
      const stepOf = (stageName: AutoOcStageName): number | null => {
        const step = Number(plan.stages.find((entry) => entry.stage === stageName)?.stepSize);
        return Number.isFinite(step) && step > 0 ? step : null;
      };
      status.coreStepMhz = stepOf('core');
      status.vramStepMhz = stepOf('vram');
      status.vramIncluded = hasVramStage;
      status.message = 'Tuning validated: the tuned settings are live but not saved. '
        + 'Review the result to apply or discard them.';
      finalized = true;
      keptLive = true;
      emit();
    } else if (success) {
      status.phase = 'completed';
      status.message = 'Verifying the applied profile…';
      emit();
      let mode: 'stock' | 'advanced' | null = null;
      try { mode = await api.setMode('advanced'); } catch { mode = null; }
      const profile = buildAutoOcProfile(plan, winners);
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
      // `activated` means the host already committed the active-profile
      // mapping for this tuple. From here on a blind baseline restore would
      // leave the store claiming the profile is active while the GPU holds the
      // pre-sweep tuple, so a committed activation is never restored over.
      const activated = save.saved && save.activated;
      // Best effort: the sweep never wrote a curve, so it must not send the
      // reset-to-default. Activation re-writes the scalar controls, so the
      // captured curve is re-applied last; the driver may still re-solve it
      // for the applied core offset (one shared tuning surface).
      let curveKept = true;
      const keepCurve = async (): Promise<boolean> => {
        if (!api.preserveCurve) return true;
        try {
          await api.preserveCurve();
          return true;
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          status.activationMessage = (status.activationMessage ? status.activationMessage + ' ' : '')
            + 'The pre-run VF curve was not restored: ' + detail;
          return false;
        }
      };
      if (activated) curveKept = await keepCurve();
      // One retry before deciding: a transient curve write must not turn a
      // fully applied profile into a failure report.
      if (activated && !curveKept) curveKept = await keepCurve();
      if (mode === 'advanced' && activated && curveKept) {
        status.applied = true;
        status.ocMode = 'advanced';
        status.validated = true;
        status.finalValidatedMhz = typeof winners.core === 'number' ? winners.core : null;
        status.journalCleared = await clearJournalWithRetry();
        status.cleanupPending = !status.journalCleared;
        status.phase = 'completed';
        status.message = tuningFinishedCore(
          status.profile?.gpuFreqOffsetMhz ?? 0,
          status.profile?.vramFreqOffsetGts ?? null,
          status.profile?.gpuVoltOffsetV !== undefined
            ? Math.round(status.profile.gpuVoltOffsetV * 1000)
            : null,
        ) + (status.journalCleared
          ? ''
          : ' The sweep journal could not be cleared; recovery may run on the next start.');
        finalized = true;
        applied = true;
        keptLive = true;
      } else if (activated) {
        // Deactivate-then-restore is the preferred shape, but the runner's API
        // has no deactivation (that lives in the modal's recovery card), so the
        // other consistent state is chosen: the committed profile stays active
        // and its tuple is re-applied and read-back verified. Restoring here
        // would be the divergence this branch exists to prevent.
        let reapplied = true;
        let reapplyDetail: string | null = null;
        const reapplyOrder: AutoOcStageName[] = ['pl', 'voltage', 'core', 'vram'];
        for (const stageName of reapplyOrder) {
          // An excluded/skipped stage was never written by the sweep: its
          // seeded "winner" is the current value, and re-writing it would
          // break the exclusion promise.
          if (plan.stages.find((entry) => entry.stage === stageName)?.skipReason !== null) continue;
          const control = winners[stageName];
          if (typeof control !== 'number' || !Number.isFinite(control)) continue;
          try {
            await api.applyControl(stageName, control);
          } catch (error) {
            reapplied = false;
            reapplyDetail = error instanceof Error ? error.message : String(error);
            break;
          }
        }
        // A core re-apply may re-solve the shared curve surface: refresh the
        // captured curve LAST when it was kept before, as the activation path
        // does. A curve that already failed twice is not retried a third time.
        if (reapplied && curveKept) curveKept = await keepCurve();
        // Only a verified kept tuple justifies dropping the recovery record.
        status.journalCleared = reapplied ? await clearJournalWithRetry() : false;
        status.cleanupPending = !status.journalCleared;
        status.ocMode = mode === 'advanced' ? 'advanced' : 'stock';
        status.modeRestored = mode === 'advanced';
        status.phase = 'failed';
        status.restored = false;
        const reasons: string[] = [];
        if (mode !== 'advanced') reasons.push('the OC mode could not be set to Advanced');
        if (!curveKept) reasons.push('the pre-run VF curve was not restored');
        status.message = (reapplied
          ? 'The Auto Tuning profile stays active with the tuned settings'
          : 'The Auto Tuning profile stays active, but the tuned settings could not all be re-applied'
            + (reapplyDetail ? ' (' + reapplyDetail + ')' : ''))
          + '; ' + reasons.join(' and ') + '. Deactivate the profile to return to the pre-sweep settings.'
          + (status.journalCleared
            ? ''
            : ' The sweep journal was kept; recovery may run on the next start.');
        finalized = true;
        keptLive = true;
        emit();
      } else {
        status.message = 'The Auto Tuning profile could not be activated; restoring the pre-sweep settings…';
        emit();
      }
    }

    if (!keptLive) {
      status.phase = 'restoring';
      if (!finalized) status.message = 'Restoring the pre-sweep settings…';
      emit();
      try {
        await api.journal({ phase: 'restoring', stage: null, target: null, lastVerifiedMhz: status.lastVerifiedMhz });
      } catch { /* the restore below is the safety-critical step */ }
      try {
        await api.restoreBaseline(baseline);
        status.restored = await api.verifyBaseline(baseline);
      } catch (error) {
        status.restored = false;
        status.restoreError = error instanceof Error ? error.message : String(error);
      }
      if (status.restored) {
        status.journalCleared = await clearJournalWithRetry();
        status.cleanupPending = !status.journalCleared;
      }
      try {
        status.ocMode = await api.restoreMode();
        status.modeRestored = true;
      } catch {
        status.modeRestored = false;
        status.ocMode = 'stock';
      }
      status.applied = false;
      if (success) {
        status.phase = 'failed';
        status.message = 'The Auto Tuning profile was not activated; the pre-sweep settings were restored.';
        finalized = true;
      }
    }

    status.activeIndex = -1;
    status.activeStage = null;
    status.endedAt = api.now();
    status.revert = lastTerminalRevert;

    if (!finalized) {
      status.phase = !status.restored
        ? 'failed'
        : cancelledByUser
          ? 'cancelled'
          : (aborted || endedEarly || fatalError || finalValidationFailed) ? 'failed' : 'completed';
      const restoreText = status.restored
        ? 'the pre-sweep settings were restored.'
        : 'the pre-sweep settings could NOT be verified as restored.';
      const terminalMessage = status.keptMessage ?? (cancelledByUser
        ? 'Cancelled; ' + restoreText
        : hostUnverified
          ? 'Not verified ('
            + (status.failure
              ? stageLabel(status.failure.stage) + ' ' + formatStageValue(status.failure.stage, status.failure.at)
                + ': ' + (String(status.failure.detail ?? '').replace(/^Unverified:\s*/i, '') || 'the host window was inconclusive')
              : 'the host window was inconclusive')
            + '); ' + restoreText
          : aborted
            ? 'Aborted (' + (status.abortReason ?? 'safety event') + '); ' + restoreText
            : endedEarly && firstStepHangMhz !== null && status.validated
            ? 'Stopped: the device stopped reporting at '
              + stageLabel('core') + ' ' + formatStageValue('core', firstStepHangMhz)
              + '. Stock core was validated for ' + AUTO_OC_FINAL_VALIDATION_SEC
              + ' s and ' + restoreText
            : endedEarly || fatalError || finalValidationFailed
              ? 'Stopped (' + (status.failure
                ? stageLabel(status.failure.stage) + ' ' + formatStageValue(status.failure.stage, status.failure.at)
                  + ': ' + (status.failure.outcome === 'session-start'
                    ? status.failure.detail
                    : status.failure.outcome)
                : 'the sweep could not finish') + '); ' + restoreText
              : (status.restored ? 'Sweep complete' : 'Sweep finished but the restore failed')
                + heldSuffix(status) + '; ' + restoreText);
      // One append for EVERY terminal phase (cancel/fail/complete) on opted-in
      // runs; a 'none' request keeps the runner-owned copy unchanged.
      status.message = appendAutoOcRecovery(terminalMessage, options.onAbort, status.revert);
    }
    emit();
  }
  return snapshot(status);
}

function stageLabel(stage: AutoOcStageName): string {
  if (stage === 'pl') return 'power limit';
  if (stage === 'voltage') return 'voltage offset';
  if (stage === 'vram') return 'VRAM clock';
  return 'core offset';
}

function heldSuffix(status: AutoOcStatus): string {
  const held = status.stages.filter((stage) => stage.state === 'held');
  if (held.length === 0) return '';
  return ' (' + held.map((stage) => stageLabel(stage.stage) + ' held at '
    + formatStageValue(stage.stage, stage.winner ?? 0)).join(', ') + ')';
}


