// The supervised manual-apply window (Task B, B4b).
//
// A manual Tuning apply writes the driver and - only when the user opted in -
// asks the host for one short stability test as validation. This module is the
// DISPLAY-ONLY state machine for that window: it decides what the banner says
// and which recovery action it may offer, from the host's own run status and
// revert fields.
//
// Durability is NOT this module's business. B2's native owner writes the
// manual lease before the write and clears it when a validation run passes, so
// the renderer never journals, never clears, and never claims a durability it
// cannot observe. Every terminal copy therefore names only what the reply said.
//
// 'validated' is true in exactly one phase - 'kept' - and 'kept' needs the
// host's authoritative 'passed' verdict on a completed run WITH measured
// probe coverage and load. The Stability
// dialog's legacy display mapping (a sampled 'completed' with zero breaches
// reads as passed) is deliberately NOT reused here: a validation claim is a
// stronger statement than a display label.

import {
  AUTO_OC_CADENCE_MS, AUTO_OC_FINAL_VALIDATION_SEC,
  AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC, autoOcStressEvidence,
} from './auto-oc.ts';
import {
  resetStockIsProven, type ResetStockRanges,
} from './auto-tuning-reset.ts';
import {
  revertSuffix, stabilityAbortReasonCopy, stabilityRevertFields,
  type StabilityRevert,
} from './stability-outcome.ts';
import { stabilityTestSummary, type StabilityTestParams } from './stability-copy.ts';

/** The supervised stability test's cadence: the same cadence every Auto Tuning
 *  window asks for (never a page-local literal). */
export const TUNING_SOAK_CADENCE_MS = AUTO_OC_CADENCE_MS;
/**
 * One manual apply gets the SAME window Auto Tuning's final stability test runs.
 * 60 s is the window that actually catches the VRAM instability (2475 MHz) on
 * the user's machine; a shorter window let a marginal tuning pass by luck.
 */
export const TUNING_SOAK_DURATION_SEC = AUTO_OC_FINAL_VALIDATION_SEC;
/**
 * The workload's probe cadence for the supervised window: one render-integrity
 * readback per submission (interval 1) - the cadence the final stability test's
 * combined session uses. The native default (8) produced ~1 check/s, which a
 * 1/64-per-check corruption can pass by luck. Interval 1 measures ~2.5–3
 * checks/s (~183 checks per 60 s): two readback slots and ~794 ms readback
 * age cap the completed readback rate.
 */
export const TUNING_SOAK_PROBE_INTERVAL = 1;
/**
 * The supervised window's REAL request values, in the shared summary order
 * (duration · load · cadence): the same 60 s autonomous window at the same
 * cadence as Auto Tuning's final stability test.
 */
export const TUNING_SOAK_PARAMS: StabilityTestParams = {
  durationSec: TUNING_SOAK_DURATION_SEC,
  loadProfile: 'autonomous',
  cadenceMs: TUNING_SOAK_CADENCE_MS,
};
/**
 * A validation claim needs measured coverage AND measured load. 150 checks is
 * five times the interval-8 default's ~30-check window; the rate alternative
 * (4/s) admits a faster window without accepting the lucky pass.
 * Interval 1 measured ~183 checks in a 60 s window.
 */
export const TUNING_SOAK_MIN_ARTIFACT_CHECKS = 150;
export const TUNING_SOAK_MIN_CHECKS_PER_SEC = 4;

/** Matches the native validation check floor: absolute count OR rate. */
export function tuningSoakChecksMeetFloor(artifactChecks: number, checksPerSec: number | null): boolean {
  return artifactChecks >= TUNING_SOAK_MIN_ARTIFACT_CHECKS
    || (checksPerSec !== null && checksPerSec >= TUNING_SOAK_MIN_CHECKS_PER_SEC);
}
/** How often the window polls its own run (the host's push is not required). */
export const TUNING_SOAK_POLL_MS = 1000;
/**
 * How long the window keeps polling AFTER its nominal deadline while the host
 * is still performing its restore. The native revert deadline is up to 20 s, so
 * a slow revert must never be misread as "the host lost the run" (unknown).
 */
export const TUNING_SOAK_REVERT_GRACE_MS = 25_000;

/**
 * The payload keys a supervised window guards. A write that landed one of
 * these changed the GPU's tuning surface and must run a stability test; the companion
 * keys (vfCurveBaseline, vfCurveResetToDefault) are not controls themselves.
 */
export const TUNING_SOAK_CONTROLS: readonly string[] = [
  'gpuFreqOffsetMhz', 'gpuVoltOffsetV', 'powerLimitW', 'tempLimitC',
  'vramFreqOffsetGts', 'vramVoltOffsetV', 'vfCurve', 'gpuLock',
];

/** The Apply card's opt-in toggle label. Shared so the page and its tests
 *  cannot drift apart. */
export const TUNING_STRESS_TEST_OPT_IN_LABEL = 'Run stability test after apply';

/**
 * Whether a landed apply must open the supervised stability test.
 *
 * The test is OPT-IN and never runs for a write that leaves the tuning surface
 * at stock: a reset-to-default, a stock-equalling apply, or a GPU-lock apply
 * that resolves to the { 0 V, 0 MHz } offset reset. `targetIsStock` is the
 * caller's verdict from the app's own stock comparison; anything it cannot
 * prove stock (null) runs, which is the conservative answer.
 */
export function tuningStressTestShouldRun(
  optedIn: boolean,
  landed: readonly string[] | null | undefined,
  targetIsStock?: boolean | null,
): boolean {
  if (optedIn !== true) return false;
  if (!Array.isArray(landed) || landed.length === 0) return false;
  return targetIsStock !== true;
}

/** The stock references a payload is judged against: the same per-control
 *  defaults Reset to default writes, plus the driver's stock VF curve. */
export interface TuningStockReference {
  defaults?: Record<string, number | null | undefined> | null;
  stockCurve?: ReadonlyArray<{ freqMhz?: number | null }> | null;
}

/**
 * Would this apply payload leave the tuning surface at stock?
 *
 * `true` only when every requested tuning control already equals the
 * reference (caps.ranges[key].default for a scalar, the { 0 V, 0 MHz } pair
 * for the lock, the driver's stock curve for the VF curve). Everything the
 * caller cannot prove stock - an unknown default, a curve with no stock
 * reference - reads as a real change, so an opt-in test is never skipped on a
 * guess.
 */
export function tuningPayloadIsStock(
  settings: Record<string, unknown> | null | undefined,
  reference: TuningStockReference | null | undefined,
): boolean {
  if (!settings || typeof settings !== 'object') return true;
  if (!reference) return false;
  for (const key of TUNING_SOAK_CONTROLS) {
    if (!Object.hasOwn(settings, key)) continue;
    const value = settings[key];
    if (value === undefined || value === null) continue;
    if (key === 'gpuLock') {
      const pair = value as { voltageV?: unknown; freqMhz?: unknown } | null;
      const voltage = Number(pair?.voltageV ?? 0);
      const freq = Number(pair?.freqMhz ?? 0);
      if (!Number.isFinite(voltage) || !Number.isFinite(freq)) return false;
      if (Math.abs(voltage) > 1e-9 || Math.abs(freq) > 1e-9) return false;
      continue;
    }
    if (key === 'vfCurve') {
      const stock = reference.stockCurve;
      if (!Array.isArray(stock) || !Array.isArray(value)) return false;
      const requested = value as ReadonlyArray<{ freqMhz?: number | null }>;
      if (stock.length !== requested.length) return false;
      for (let index = 0; index < stock.length; index += 1) {
        if (Number(stock[index]?.freqMhz) !== Number(requested[index]?.freqMhz)) return false;
      }
      continue;
    }
    const fallback = reference.defaults?.[key];
    if (typeof fallback !== 'number' || !Number.isFinite(fallback)) return false;
    if (typeof value !== 'number' || !Number.isFinite(value)) return false;
    if (Math.abs(value - fallback) > 1e-6) return false;
  }
  return true;
}

/** What a supervised re-read of the driver MEANS for the page's controls. */
export interface TuningRevertRead {
  /** The read answered. When false the page shows unknown - never the
   *  pre-revert values it was still painting. */
  readable: boolean;
  /** resetStockIsProven: the read POSITIVELY proves the GPU is back at stock
   *  (every exposed control readable and at its stock target). */
  stock: boolean;
  /** Per-control RAW read-back for the controls the page exposes. A null entry
   *  was unreadable in THIS read - it is never a remembered value. */
  values: Record<string, number | null>;
}

/**
 * The display state a supervised revert's re-read produces.
 *
 * The page paints its cards from `values`/`applied`, which outlive a render,
 * and the host's revert changes the HARDWARE without pushing a store update.
 * So after a revert the page re-reads getCurrentSettings + capabilities and
 * asks this helper what that read means: `stock` is the same positive proof
 * Reset to default uses (an unreadable control is unproven, not stock), and
 * every value comes from THIS read - a control the read could not answer is
 * null, never the applied value the cards were showing before.
 */
export function tuningRevertRead(
  state: Record<string, unknown> | null | undefined,
  caps: ResetStockRanges | null | undefined,
  controls: readonly string[],
  options: { curve: boolean },
): TuningRevertRead {
  if (!state) return { readable: false, stock: false, values: {} };
  const values: Record<string, number | null> = {};
  for (const key of controls) {
    const raw = state[key];
    values[key] = typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
  }
  return { readable: true, stock: resetStockIsProven(state, caps, options), values };
}

export type TuningSupervisePhase =
  | 'idle'
  | 'soaking'
  | 'kept'
  | 'reverted'
  | 'revert-failed'
  | 'unsoaked';

/** What the window is bound to. A reply for another device, another apply or
 *  another run can never move this window. */
export interface TuningSuperviseBinding {
  deviceId: number | null;
  deviceKey: string;
  generation: number;
  /** The page's write generation at the moment this window opened. A later
   *  write (even apply-only) retires the settled banner. */
  writeGeneration?: number;
  /** The abort policy the window ASKED the host for. A supervised run asks for
   *  'restore-lkg', so a terminal that reports no revert is a host contract
   *  violation, not a test result. */
  onAbort?: 'none' | 'restore-lkg' | 'reset-default' | null;
}

export interface TuningSuperviseState extends TuningSuperviseBinding {
  phase: TuningSupervisePhase;
  /** Null between the apply and the host's start reply. */
  runId: string | null;
  /** The window in seconds: the host's own `effectiveDurationSec` once it
   *  answered, else the request. The host owns its clamp, so the copy follows
   *  it instead of promising a length the run does not have. */
  durationSec: number;
  startedAtMs: number | null;
  /** First status counter and monotonic receipt time, bound to this run. */
  throughputBaseline: { bytes: number; timestampMs: number; deviceId: number | null; deviceKey: string; generation: number } | null;
  throughputObserved: boolean;
  throughputInvalid: boolean;
  throughputLastBytes: number | null;
  throughputLastTimestampMs: number | null;
  /** The user closed the countdown; the run keeps guarding the tuning. */
  dismissed: boolean;
  /** The user asked the host to end the soak now (its revert is pending). */
  revertRequested: boolean;
  /** True ONLY on the host's authoritative pass (phase 'kept'). */
  validated: boolean;
  revert: StabilityRevert | null;
  /** The honest sentence for the terminal (or degraded) state. */
  detail: string;
  /** Offer "Reset to defaults" because the tuning may still be applied. */
  resetPrompt: boolean;
  outcome: string | null;
  abortReason: string | null;
  samples: number;
  /** Completed artifact readbacks the host reported for this window. */
  artifactChecks: number;
  /** Raw checks/second (published, else artifactChecks / elapsed time). */
  checksPerSec: number | null;
  /** The window's unique-DRAM rate, or null when the host published none. */
  bytesPerSec: number | null;
  /** The page's write generation at the moment this window opened. */
  writeGeneration: number;
  /** The host lost the run before it settled: the OUTCOME is unknown, never
   *  "the tuning was kept". */
  outcomeUnknown: boolean;
  /** The tuning is applied but was never validated (a refused, lost, or
   *  weak-evidence run). */
  appliedUnvalidated: boolean;
  /** The host REFUSED to start the run: there is no run to revert, so the page
   *  promotes the verified manual reset. */
  refusedStart: boolean;
  /** The abort policy the window asked the host for. */
  onAbort: 'none' | 'restore-lkg' | 'reset-default' | null;
}

/** The host status fields this machine reads. A StabilityRunStatus is a
 *  structural superset, so the page passes its reply unchanged. */
export interface TuningSoakStatus {
  runId?: string | null;
  state?: string | null;
  known?: boolean | null;
  outcome?: string | null;
  abortReason?: string | null;
  abortDetails?: unknown;
  sampleCount?: number | null;
  /** Completed artifact readbacks the workload performed in this window. */
  artifactChecks?: number | null;
  /** Effective probe coverage, when the host publishes it on a status. */
  probeCoverage?: {
    checks?: number | null;
    checksPerSec?: number | null;
    checksPerSecRaw?: number | null;
    elapsedSec?: number | null;
    elapsedSecRaw?: number | null;
    windowSec?: number | null;
  } | null;
  /** Cumulative unique-DRAM bytes the workload retired. */
  workloadUniqueBytes?: number | null;
  /** The host's published since-start unique traffic rate. */
  workloadUniqueBytesPerSec?: number | null;
  /** The host's own window length (its clamp wins over the request). */
  effectiveDurationSec?: number | null;
  /** The host's own account of a workload that did not stress the GPU. */
  workloadReason?: string | null;
  workloadError?: string | null;
  /** The run's echoed PHYSICAL identity. A matching run id on another GPU is
   *  not this window's verdict. */
  target?: { id?: number | null; deviceKey?: string | null } | null;
  revertState?: StabilityRevert['revertState'];
  reverted?: StabilityRevert['reverted'];
  revertTarget?: StabilityRevert['revertTarget'];
  revertError?: StabilityRevert['revertError'];
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function bytesPerSecText(bytesPerSec: number | null): string {
  if (bytesPerSec === null) return 'no unique-throughput reading';
  const gb = bytesPerSec / 1e9;
  return (gb < 10 ? Math.round(gb * 10) / 10 : Math.round(gb)) + ' GB/s unique';
}

export interface TuningSoakCoverage {
  /** Both the coverage floor and the load floor were measured. */
  ok: boolean;
  artifactChecks: number;
  checksPerSec: number | null;
  bytesPerSec: number | null;
  /** "255 checks, 8.5/s · 128 GB/s unique" - the measured evidence. */
  text: string;
  /** Why the window is not validation evidence, or null when it is. */
  why: string | null;
}

/**
 * The supervised window's own evidence gate.
 *
 * A host 'passed' verdict is necessary but NOT sufficient: a window with too
 * few render-integrity checks (the interval-8 default's ~30 in 30 s) can pass a
 * corruption with a 1/64 per-check hit rate by luck, and a window that never
 * stressed the GPU proves nothing about the setting. Both floors must be
 * measured; absent throughput is "unverified", never a fabricated pass.
 */
export function tuningSoakCoverage(
  status: TuningSoakStatus,
  durationSec: number,
  window: { uniqueBytes: number; elapsedMs: number } | null = null,
): TuningSoakCoverage {
  const reportedChecks = finiteNumber(status.artifactChecks)
    ?? finiteNumber(status.probeCoverage?.checks) ?? 0;
  const artifactChecks = Math.max(0, Math.floor(reportedChecks));
  const elapsedSec = finiteNumber(status.probeCoverage?.elapsedSecRaw);
  // Decisions must use the raw rate, never the display-rounded checksPerSec.
  const checksPerSec = finiteNumber(status.probeCoverage?.checksPerSecRaw)
    ?? (elapsedSec !== null && elapsedSec > 0 ? artifactChecks / elapsedSec : null);
  const stress = autoOcStressEvidence({
    uniqueBytes: window?.uniqueBytes ?? null,
    elapsedMs: window?.elapsedMs ?? null,
    checksPerSec,
  });
  const checksOk = tuningSoakChecksMeetFloor(artifactChecks, checksPerSec);
  const throughputOk = stress.measured && !stress.collapsed && stress.bytesPerSec !== null;
  const checksText = artifactChecks + ' checks, '
    + (checksPerSec === null ? 'rate unavailable' : checksPerSec.toFixed(1) + '/s');
  const rateText = bytesPerSecText(stress.bytesPerSec);
  let why: string | null = null;
  if (!checksOk && !throughputOk) {
    why = 'the window recorded ' + checksText + ' (under the ' + TUNING_SOAK_MIN_ARTIFACT_CHECKS
      + '-check / ' + TUNING_SOAK_MIN_CHECKS_PER_SEC + ' checks/s floor) and ' + rateText
      + ' (under the ' + (AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC / 1e9) + ' GB/s floor)';
  } else if (!checksOk) {
    why = 'the window recorded ' + checksText + ', under the ' + TUNING_SOAK_MIN_ARTIFACT_CHECKS
      + '-check / ' + TUNING_SOAK_MIN_CHECKS_PER_SEC + ' checks/s floor';
  } else if (stress.bytesPerSec === null) {
    why = 'the host published no throughput evidence (' + checksText + ')';
  } else if (!stress.measured) {
    why = 'the window was too short to measure throughput (' + checksText + ')';
  } else if (!throughputOk) {
    why = 'the window recorded ' + checksText + ' but only ' + rateText + ', under the '
      + (AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC / 1e9) + ' GB/s floor';
  }
  return {
    ok: checksOk && throughputOk,
    artifactChecks,
    checksPerSec,
    bytesPerSec: stress.bytesPerSec,
    text: checksText + ' · ' + rateText,
    why,
  };
}

export function idleTuningSupervise(): TuningSuperviseState {
  return {
    phase: 'idle',
    deviceId: null,
    deviceKey: '',
    generation: 0,
    runId: null,
    durationSec: TUNING_SOAK_DURATION_SEC,
    startedAtMs: null,
    throughputBaseline: null,
    throughputObserved: false,
    throughputInvalid: false,
    throughputLastBytes: null,
    throughputLastTimestampMs: null,
    dismissed: false,
    revertRequested: false,
    validated: false,
    revert: null,
    detail: '',
    resetPrompt: false,
    outcome: null,
    abortReason: null,
    samples: 0,
    artifactChecks: 0,
    checksPerSec: null,
    bytesPerSec: null,
    writeGeneration: 0,
    outcomeUnknown: false,
    appliedUnvalidated: false,
    refusedStart: false,
    onAbort: null,
  };
}

/** Open the window as soon as the apply has landed - before the host's start
 *  reply - so writes are serialized from that instant. */
export function beginTuningSupervise(
  binding: TuningSuperviseBinding,
  durationSec = TUNING_SOAK_DURATION_SEC,
): TuningSuperviseState {
  const duration = Number.isFinite(durationSec) && durationSec > 0
    ? Math.floor(durationSec)
    : TUNING_SOAK_DURATION_SEC;
  return {
    ...idleTuningSupervise(),
    phase: 'soaking',
    deviceId: binding.deviceId,
    deviceKey: binding.deviceKey,
    generation: binding.generation,
    writeGeneration: binding.writeGeneration ?? 0,
    onAbort: binding.onAbort ?? null,
    durationSec: duration,
    // The countdown starts with the host's run, not with the request: until
    // the start reply lands there is no window to count down.
    startedAtMs: null,
  };
}

/**
 * The host's start reply arrived: bind the run id and start the countdown.
 *
 * The reply also carries the run's own `effectiveDurationSec`. That field is
 * the authority on the window the host is actually running, so the countdown
 * counts IT down - never the renderer's requested constant.
 */
export function attachTuningSuperviseRun(
  state: TuningSuperviseState,
  runId: string | null | undefined,
  nowMs: number,
  effectiveDurationSec?: number | null,
): TuningSuperviseState {
  if (state.phase !== 'soaking') return state;
  if (typeof runId !== 'string' || runId.length === 0) return state;
  const durationSec = hostWindowSec(effectiveDurationSec) ?? state.durationSec;
  return { ...state, runId, startedAtMs: nowMs, dismissed: false, durationSec };
}

/**
 * The host refused to start the soak (unsafe TDR policy, an active run, no GPU
 * identity). The APPLY stays: the tuning is applied and unvalidated, and there
 * is no run to revert, so the verified manual reset is offered (and promoted).
 */
export function refuseTuningSupervise(state: TuningSuperviseState, reason: unknown): TuningSuperviseState {
  if (state.phase !== 'soaking') return state;
  return {
    ...state,
    phase: 'unsoaked',
    runId: null,
    startedAtMs: null,
    dismissed: false,
    validated: false,
    revert: null,
    // No run exists to revert: the reset is the only way back to stock.
    resetPrompt: true,
    refusedStart: true,
    appliedUnvalidated: true,
    detail: 'The stability test could not start: ' + sentence(reasonText(reason))
      + ' The tuning is applied but NOT validated; reset it to return to stock.',
  };
}

/** The window lost its run (the host no longer tracks it, or stopped
 *  answering). Nothing is claimed either way, and the tuning is applied and
 *  UNVALIDATED - so the verified manual reset stays on offer. */
export function loseTuningSupervise(state: TuningSuperviseState, reason: unknown): TuningSuperviseState {
  if (state.phase !== 'soaking') return state;
  return {
    ...state,
    phase: 'unsoaked',
    runId: null,
    startedAtMs: null,
    dismissed: false,
    validated: false,
    revert: null,
    resetPrompt: true,
    // The run never settled: the OUTCOME is unknown, so the banner must not
    // read as "the tuning was kept".
    outcomeUnknown: true,
    appliedUnvalidated: true,
    detail: 'The stability test could not be confirmed: ' + sentence(reasonText(reason))
      + ' The tuning is applied but NOT validated, and its outcome is unknown.',
  };
}

/**
 * Advance from a host run status.
 *
 * Only a window in 'soaking' moves, and only on its OWN run id: a terminal
 * state is final, so a late reply for an older apply cannot rewrite a newer
 * window and cannot resurrect a settled one.
 */
export function advanceTuningSupervise(
  state: TuningSuperviseState,
  status: TuningSoakStatus | null | undefined,
  timestampMs?: number,
): TuningSuperviseState {
  if (state.phase !== 'soaking' || !status) return state;
  const runId = typeof status.runId === 'string' && status.runId.length > 0 ? status.runId : null;
  // A reply must name THIS window's run. A status with no id (or another id)
  // cannot settle a window that was bound to a run.
  if (state.runId !== null && runId !== state.runId) return state;
  // ...and the run's ECHOED PHYSICAL IDENTITY must be this window's GPU: a
  // matching run id on another adapter is not this tuple's verdict.
  const echoedKey = typeof status.target?.deviceKey === 'string' && status.target.deviceKey.length > 0
    ? status.target.deviceKey : null;
  const echoedId = finiteNumber(status.target?.id);
  if ((echoedKey !== null && state.deviceKey.length > 0 && echoedKey !== state.deviceKey)
    || (echoedId !== null && state.deviceId !== null && echoedId !== state.deviceId)) {
    return { ...state, throughputInvalid: true };
  }
  /**
   * A POSITIVE verdict needs the window's own GPU identity and no contradiction.
   * The window is always opened for a keyed adapter (the page refuses to start
   * otherwise), so an unkeyed window can never validate; a host that publishes
   * no echoed identity at all is still bound by the run id it was opened with.
   */
  const identityConfirmed = state.deviceKey.length > 0
    && (echoedKey === null || echoedKey === state.deviceKey);
  // ...and nothing can settle the window before the host bound a run: the
  // pre-start window has no run that could have completed, aborted or become
  // unknown, so such a reply would be someone else's verdict.
  const terminalReply = status.state === 'completed' || status.state === 'aborted'
    || status.state === 'unknown' || status.known === false;
  if (state.runId === null && terminalReply) return state;
  // Capture exactly the first bound status; missing data cannot be repaired by
  // treating a later status as the beginning of the supervised window.
  if (state.runId !== null) {
    const bytes = finiteNumber(status.workloadUniqueBytes);
    const time = finiteNumber(timestampMs);
    const valid = bytes !== null && bytes >= 0 && time !== null;
    const baseline = state.throughputBaseline;
    const changedBinding = baseline !== null && (baseline.deviceId !== state.deviceId
      || baseline.deviceKey !== state.deviceKey || baseline.generation !== state.generation);
    const regressed = valid && ((state.throughputLastBytes !== null && bytes < state.throughputLastBytes)
      || (state.throughputLastTimestampMs !== null && time < state.throughputLastTimestampMs));
    state = {
      ...state,
      throughputObserved: true,
      throughputBaseline: !state.throughputObserved && valid
        ? { bytes, timestampMs: time, deviceId: state.deviceId, deviceKey: state.deviceKey, generation: state.generation }
        : baseline,
      throughputInvalid: state.throughputInvalid || changedBinding || regressed || (!state.throughputObserved && !valid),
      throughputLastBytes: valid ? bytes : state.throughputLastBytes,
      throughputLastTimestampMs: valid ? time : state.throughputLastTimestampMs,
    };
  }
  const revert = stabilityRevertFields(status);
  const outcome = typeof status.outcome === 'string' ? status.outcome : null;
  const abortReason = typeof status.abortReason === 'string' ? status.abortReason : null;
  const samples = typeof status.sampleCount === 'number' && Number.isFinite(status.sampleCount)
    ? Math.max(0, Math.floor(status.sampleCount))
    : 0;
  // The host's own window is authoritative for the copy: a clamped or
  // lengthened run is never described as the renderer's requested constant.
  const durationSec = hostWindowSec(status.effectiveDurationSec) ?? state.durationSec;
  // The host's own reason for a run that never stressed the GPU. It is only
  // ever quoted, never interpreted.
  const reason = hostReasonText(status.workloadReason, status.workloadError);
  const baseline = state.throughputBaseline;
  const finalBytes = finiteNumber(status.workloadUniqueBytes);
  const finalTime = finiteNumber(timestampMs);
  const window = !state.throughputInvalid && baseline && finalBytes !== null && finalBytes >= baseline.bytes
    && finalTime !== null && finalTime > baseline.timestampMs
    ? { uniqueBytes: finalBytes - baseline.bytes, elapsedMs: finalTime - baseline.timestampMs }
    : null;
  const coverage = tuningSoakCoverage(status, durationSec, window);
  const evidence = {
    outcome, abortReason, samples,
    artifactChecks: coverage.artifactChecks,
    checksPerSec: coverage.checksPerSec,
    bytesPerSec: coverage.bytesPerSec,
  };

  // The host lost the run: there is no verdict and no revert to report.
  if (status.state === 'unknown' || status.known === false) {
    return {
      ...state,
      durationSec,
      phase: 'unsoaked',
      runId: null,
      startedAtMs: null,
      dismissed: false,
      validated: false,
      revert: null,
      resetPrompt: true,
      outcomeUnknown: true,
      appliedUnvalidated: true,
      ...evidence,
      detail: 'The host no longer tracks this stability test run, so its outcome is UNKNOWN.'
        + ' The tuning is applied but NOT validated - reset it or check the controls before the next apply.',
    };
  }
  if (status.state !== 'completed' && status.state !== 'aborted') {
    return { ...state, durationSec, revert: revert ?? state.revert, ...evidence };
  }

  // Terminal. A reported revert FAILURE is loud everywhere and outranks any
  // verdict a contradictory reply might also carry.
  if (revert?.revertState === 'failed') {
    return {
      ...state,
      durationSec,
      phase: 'revert-failed',
      dismissed: false,
      validated: false,
      revert,
      resetPrompt: true,
      ...evidence,
      detail: stressVerdictText(outcome, abortReason, reason, status.abortDetails) + ', and the automatic revert failed.',
    };
  }
  // The ONLY validation claim: the host's own pass on a completed run.
  if (status.state === 'completed' && outcome === 'passed') {
    if (!identityConfirmed) {
      // A pass that cannot be tied to this GPU is not a validation claim: the
      // tuning may still be applied, so the manual reset stays on offer.
      return {
        ...state,
        durationSec,
        phase: 'unsoaked',
        dismissed: false,
        validated: false,
        revert: null,
        resetPrompt: true,
        outcomeUnknown: true,
        ...evidence,
        detail: 'The host did not confirm that this stability test run belongs to this GPU.'
          + ' This tuning is not validated.',
      };
    }
    // A host pass is necessary, not sufficient: the window must also have
    // MEASURED enough render-integrity checks and GPU throughput. A weak
    // window is applied-but-unvalidated, never a silent pass.
    if (!coverage.ok) {
      const why = coverage.why ?? 'the window did not prove coverage and load';
      if (revert?.revertState === 'pending') {
        // The host is already reverting this window: keep the window open so
        // the settled revert (or its failure) lands instead of settling early.
        return {
          ...state,
          durationSec,
          revert,
          resetPrompt: false,
          ...evidence,
          detail: 'The host reported a pass, but ' + why
            + ', so this tuning is not validated. Waiting for the host revert...',
        };
      }
      if (revert?.reverted === true || revert?.revertState === 'reverted') {
        return {
          ...state,
          durationSec,
          phase: 'reverted',
          dismissed: false,
          validated: false,
          revert,
          resetPrompt: false,
          ...evidence,
          detail: 'The host reported a pass, but ' + why
            + ', so this tuning was not validated and was reverted.',
        };
      }
      return {
        ...state,
        durationSec,
        phase: 'unsoaked',
        dismissed: false,
        validated: false,
        revert: revert ?? null,
        resetPrompt: true,
        outcomeUnknown: false,
        appliedUnvalidated: true,
        ...evidence,
        detail: 'The host reported a pass, but ' + why
          + ', so this tuning is NOT validated.'
          + ' The tuning is applied but NOT validated - reset it or check the controls before the next apply.',
      };
    }
    return {
      ...state,
      durationSec,
      phase: 'kept',
      dismissed: false,
      validated: true,
      revert: null,
      resetPrompt: false,
      ...evidence,
      detail: 'The ' + durationSec + ' s stability test passed ('
        + coverage.text + '); the tuning stays applied.',
    };
  }
  // A revert the host is still performing is not terminal: keep the window
  // open so the settled result (reverted or failed) lands.
  if (revert?.revertState === 'pending') {
    return { ...state, durationSec, revert, resetPrompt: false, ...evidence };
  }
  if (revert?.reverted === true || revert?.revertState === 'reverted') {
    return {
      ...state,
      durationSec,
      phase: 'reverted',
      dismissed: false,
      validated: false,
      revert,
      resetPrompt: false,
      ...evidence,
      detail: stressVerdictText(outcome, abortReason, reason, status.abortDetails) + ', so the tuning was not kept.',
    };
  }
  // Terminal non-pass with NO revert evidence. When this run ASKED the host for
  // 'restore-lkg', the missing revert is a HOST CONTRACT VIOLATION, not a
  // statement about the test: name it as such so the user understands the
  // tuning is still on the GPU and must be reset by hand.
  const askedForRevert = state.onAbort === 'restore-lkg' || state.onAbort === 'reset-default';
  const noRevert = revert?.revertState === 'none' || revert === null || revert === undefined;
  return {
    ...state,
    durationSec,
    phase: 'unsoaked',
    dismissed: false,
    validated: false,
    revert: revert ?? null,
    resetPrompt: true,
    appliedUnvalidated: true,
    ...evidence,
    detail: askedForRevert && noRevert
      ? 'Host contract violation: the supervised run asked for ' + state.onAbort
        + ', but the host reported no revert for it. The tuning is still applied and '
        + 'unvalidated - reset it manually before the next apply.'
      : stressVerdictText(outcome, abortReason, reason, status.abortDetails)
        + ', and the host reported no revert - the tuning may still be applied.',
  };
}

/** The countdown banner was closed. The run keeps guarding the tuning. */
export function dismissTuningSupervise(state: TuningSuperviseState): TuningSuperviseState {
  if (state.phase === 'idle') return state;
  return { ...state, dismissed: true };
}

/** The user chose "Revert now": the host is ending the stability test and its
 *  revert-on-abort policy is restoring the last verified tuning. */
export function requestTuningSuperviseRevert(state: TuningSuperviseState): TuningSuperviseState {
  if (state.phase !== 'soaking' || state.revertRequested) return state;
  return { ...state, revertRequested: true };
}

/** A verified "Reset to defaults" put this GPU back to stock. */
export function markTuningSuperviseReset(
  state: TuningSuperviseState,
  detail?: string | null,
): TuningSuperviseState {
  const resetting = state.phase === 'revert-failed' || (state.phase === 'unsoaked' && state.resetPrompt);
  if (!resetting) return state;
  const text = typeof detail === 'string' && detail.trim().length > 0
    ? sentence(detail)
    : 'Reset to defaults verified stock values on this GPU.';
  return {
    ...state,
    phase: 'reverted',
    dismissed: false,
    validated: false,
    revert: null,
    resetPrompt: false,
    outcomeUnknown: false,
    appliedUnvalidated: false,
    refusedStart: false,
    detail: text,
  };
}

/** True while the window owns the tuning: a second write must be refused. */
export function tuningSuperviseBlocksWrites(state: TuningSuperviseState): boolean {
  return state.phase === 'soaking';
}

/**
 * Whether this SETTLED window changed the tuning on the GPU, so the page must
 * re-read the driver and repaint the cards from the hardware.
 *
 * 'reverted' is the one phase that covers every restore: the host's own revert
 * (to LKG or to stock), its stock fallback, and the verified manual reset that
 * `markTuningSuperviseReset` settles here. A 'kept' window leaves the tuning
 * applied (nothing to repaint); a failed or unsoaked window is repainted by the
 * reset that settleSupervise exercises for it.
 */
export function tuningSuperviseRevertedTuning(state: TuningSuperviseState): boolean {
  return state.phase === 'reverted';
}

/**
 * Whether this SETTLED window should exercise the bound "Reset to defaults" by
 * itself.
 *
 * A failed revert (`revert-failed`) or a non-pass that still offers the reset
 * leaves the tuning applied (or its revert unproven), so the reset is exactly
 * what the verdict asks for. A run that requested NO recovery
 * (`onAbort: 'none'`) is never reset by the page: that run never promised the
 * host would restore anything.
 */
export function tuningSuperviseWantsAutoReset(state: TuningSuperviseState): boolean {
  if (state.onAbort === 'none') return false;
  return state.phase === 'revert-failed' || (state.phase === 'unsoaked' && state.resetPrompt);
}

/**
 * The auto-reset gate: ONCE per WRITE generation. Returns the generation the
 * page must stamp before invoking the reset, or null when this settle must not
 * reset (not a resetPrompt state, or already reset for this generation).
 */
export function tuningSuperviseAutoResetGeneration(
  state: TuningSuperviseState,
  lastAutoResetGeneration: number,
): number | null {
  if (!tuningSuperviseWantsAutoReset(state)) return null;
  const previous = Number.isFinite(lastAutoResetGeneration) ? lastAutoResetGeneration : -1;
  return state.writeGeneration > previous ? state.writeGeneration : null;
}

/** True when this reply belongs to the window this caller opened. */
export function tuningSuperviseAccepts(
  state: TuningSuperviseState,
  runId: string | null | undefined,
  binding: TuningSuperviseBinding,
): boolean {
  if (state.phase !== 'soaking' || state.runId === null) return false;
  if (typeof runId !== 'string' || runId !== state.runId) return false;
  return state.generation === binding.generation
    && state.deviceId === binding.deviceId
    && state.deviceKey === binding.deviceKey;
}

/** Whole seconds left in the window (rounded up, never negative). */
export function tuningSuperviseRemainingSec(state: TuningSuperviseState, nowMs: number): number {
  if (state.phase !== 'soaking' || state.startedAtMs === null) return 0;
  if (!Number.isFinite(nowMs)) return 0;
  const elapsedSec = Math.max(0, nowMs - state.startedAtMs) / 1000;
  return Math.max(0, Math.ceil(state.durationSec - elapsedSec));
}

export type TuningSuperviseActionId = 'revert-now' | 'cancel' | 'dismiss' | 'reset';

export interface TuningSuperviseAction {
  id: TuningSuperviseActionId;
  label: string;
  tone: 'danger' | 'ghost' | 'primary';
}

export interface TuningSuperviseView {
  visible: boolean;
  title: string;
  message: string;
  tone: 'info' | 'success' | 'error';
  /** 0..1 while the countdown runs; null when there is no progress bar. */
  progress: number | null;
  actions: TuningSuperviseAction[];
  validated: boolean;
}

const HIDDEN_VIEW: TuningSuperviseView = {
  visible: false, title: '', message: '', tone: 'info', progress: null, actions: [], validated: false,
};

const DISMISS: TuningSuperviseAction = { id: 'dismiss', label: 'Dismiss', tone: 'ghost' };
const RESET: TuningSuperviseAction = { id: 'reset', label: 'Reset to defaults', tone: 'danger' };

/** The page's CURRENT context: the banner only speaks for its own GPU and for
 *  the write that opened it. */
export interface TuningSuperviseCurrent {
  deviceId: number | null;
  deviceKey: string;
  /** The page's write generation; a later write retires this banner. */
  writeGeneration: number;
}

/**
 * What the banner renders. The revert suffix always rides the terminal copy,
 * so a host revert (or its failure) is named exactly as the host reported it.
 *
 * `current` scopes the banner to the ORIGINATING device and write generation:
 * after a GPU switch, or after a later write (even an apply-only one) replaced
 * the tuning, a settled verdict describes a tuple that is no longer the one on
 * screen and is hidden instead of misattributed.
 */
export function tuningSuperviseView(
  state: TuningSuperviseState,
  nowMs: number,
  current?: TuningSuperviseCurrent | null,
): TuningSuperviseView {
  // One gate for every branch: no branch can invent validation.
  const validated = state.phase === 'kept' && state.validated === true;
  if (current) {
    if (state.phase !== 'idle') {
      // The device id is the hard scope; the physical key is compared only
      // when BOTH sides published one (an unidentified adapter still gets its
      // own banner).
      if (current.deviceId !== state.deviceId) return HIDDEN_VIEW;
      if (state.deviceKey.length > 0 && current.deviceKey.length > 0
        && current.deviceKey !== state.deviceKey) return HIDDEN_VIEW;
    }
    if (typeof current.writeGeneration === 'number'
      && current.writeGeneration !== state.writeGeneration) {
      return HIDDEN_VIEW;
    }
  }
  // One dismissal gate for every phase. Dismissing the countdown leaves the
  // run guarding the tuning; dismissing a settled verdict hides it for good
  // (until a new apply opens a new window), which is what the Dismiss button
  // promises. The state itself is untouched, so nothing is re-claimed.
  if (state.dismissed) return HIDDEN_VIEW;
  const suffix = revertSuffix(state.revert);
  switch (state.phase) {
    case 'idle':
      return HIDDEN_VIEW;
    case 'soaking': {
      if (state.runId === null) {
        return {
          visible: true,
          title: 'Stability test',
          message: 'Starting the stability test... ' + stabilityTestSummary(TUNING_SOAK_PARAMS),
          tone: 'info',
          progress: null,
          actions: [{ id: 'cancel', label: 'Cancel', tone: 'ghost' }],
          validated: false,
        };
      }
      if (state.revertRequested) {
        return {
          visible: true,
          title: 'Stability test',
          message: 'Reverting the tuning now...',
          tone: 'info',
          progress: null,
          actions: [],
          validated: false,
        };
      }
      const remaining = tuningSuperviseRemainingSec(state, nowMs);
      const elapsedSec = state.startedAtMs === null
        ? 0
        : Math.max(0, nowMs - state.startedAtMs) / 1000;
      return {
        visible: true,
        title: 'Stability test',
        // The remaining seconds always name their window, so a mid-run
        // "next 10 s" can never be read as a 10 s test.
        message: remaining > 0
          ? 'Keeping this tuning if the next ' + remaining + ' s stay clean'
            + (remaining < state.durationSec
              ? ' (test: ' + stabilityTestSummary({ ...TUNING_SOAK_PARAMS, durationSec: state.durationSec }) + ')'
              : '')
            + '. Revert now to undo.'
          : 'Finishing the stability test. Revert now to undo.',
        tone: 'info',
        progress: state.durationSec > 0
          ? Math.min(1, Math.max(0, elapsedSec / state.durationSec))
          : null,
        actions: [
          { id: 'revert-now', label: 'Revert now', tone: 'danger' },
          { id: 'cancel', label: 'Cancel', tone: 'ghost' },
        ],
        validated: false,
      };
    }
    case 'kept':
      return {
        visible: true,
        title: 'Tuning kept and validated',
        message: state.detail + suffix,
        tone: 'success',
        progress: null,
        actions: [DISMISS],
        validated,
      };
    case 'reverted':
      return {
        visible: true,
        title: 'Tuning reverted',
        message: state.detail + suffix,
        tone: 'info',
        progress: null,
        actions: [DISMISS],
        validated,
      };
    case 'revert-failed':
      return {
        visible: true,
        title: 'Revert failed',
        message: state.detail + suffix,
        tone: 'error',
        progress: null,
        actions: [RESET, DISMISS],
        validated,
      };
    case 'unsoaked':
      return {
        visible: true,
        // A refused start is not a failed test, and a lost run is NOT "kept
        // without a stability test": each state names itself exactly.
        title: state.refusedStart
          ? 'Stability test could not start'
          : state.outcomeUnknown
            ? 'Stability test outcome unknown'
            : state.resetPrompt ? 'Stability test did not pass' : 'Tuning kept without a stability test',
        message: state.detail + suffix,
        tone: state.resetPrompt ? 'error' : 'info',
        progress: null,
        actions: state.resetPrompt ? [RESET, DISMISS] : [DISMISS],
        validated,
      };
    default:
      return HIDDEN_VIEW;
  }
}

/**
 * Whether a landed GPU-lock pair needs the supervised stability test.
 *
 * A real lock pins the clock/voltage (a wrong pair is a high-risk write), so
 * it is tested like any other landed control. The clamped { 0 V, 0 MHz } pair
 * is the OFFSET RESET - it moves toward stock and needs no validation window.
 */
export function lockApplyNeedsSoak(
  pair: { voltageV?: number | null; freqMhz?: number | null } | null | undefined,
): boolean {
  if (!pair) return false;
  const voltage = typeof pair.voltageV === 'number' && Number.isFinite(pair.voltageV) ? pair.voltageV : 0;
  const freq = typeof pair.freqMhz === 'number' && Number.isFinite(pair.freqMhz) ? pair.freqMhz : 0;
  return Math.abs(voltage) > 1e-9 || Math.abs(freq) > 1e-9;
}

/**
 * Which tuning controls this apply actually landed.
 *
 * A no-op write changed nothing and needs no stability test; the page passes its
 * own no-op test. An absent per-control block is no evidence, so nothing is
 * reported as landed. `stateIsStock` is the post-write verdict from the app's
 * own stock comparison: a write that leaves the surface at stock (a reset to
 * default, a stock-equalling apply) landed nothing worth validating, so it
 * returns [].
 */
export function tuningSoakTrigger(
  settings: Record<string, unknown> | null | undefined,
  perControl: Record<string, { ok?: boolean | null } | null | undefined> | null | undefined,
  isNoop?: ((key: string) => boolean) | null,
  stateIsStock?: boolean | null,
): string[] {
  if (!settings || !perControl) return [];
  // A stock-equalling write needs no validation window: there is nothing new
  // to guard, and the native lease stays unwritten.
  if (stateIsStock === true) return [];
  const landed: string[] = [];
  for (const key of TUNING_SOAK_CONTROLS) {
    if (!Object.hasOwn(settings, key)) continue;
    if (settings[key] === undefined || settings[key] === null) continue;
    if (perControl[key]?.ok !== true) continue;
    if (isNoop && isNoop(key)) continue;
    landed.push(key);
  }
  return landed;
}

/** The host's own window length, or null when it published nothing usable. */
function hostWindowSec(value: unknown): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) return null;
  return Math.floor(value);
}

/** The host's own reason sentence, trimmed, or null when it published none. */
function hostReasonText(...values: ReadonlyArray<string | null | undefined>): string | null {
  for (const value of values) {
    if (typeof value !== 'string') continue;
    const trimmed = value.trim().replace(/[.\s]+$/, '');
    if (trimmed.length > 0) return trimmed;
  }
  return null;
}

/**
 * One-line verdict from the host's terminal run fields.
 *
 * A known native abort reason names itself through the shared vocabulary. An
 * unknown one is never invented; the only other evidence the host published -
 * its own workload reason/error - is quoted instead, so a failed supervised
 * run never reaches the banner as a bare "error" or "failed".
 */
function stressVerdictText(
  outcome: string | null,
  abortReason: string | null,
  workloadReason: string | null,
  abortDetails: unknown,
): string {
  switch (outcome) {
    case 'aborted': {
      const copy = stabilityAbortReasonCopy(abortReason, abortDetails);
      const prefix = 'Aborted - ';
      if (copy.startsWith(prefix)) return 'The stability test aborted - ' + copy.slice(prefix.length);
      return workloadReason === null
        ? 'The stability test aborted'
        : 'The stability test aborted - ' + workloadReason;
    }
    case 'cancelled': return 'The stability test was cancelled';
    case 'no-workload':
      return workloadReason === null
        ? 'No GPU workload was detected during the stability test'
        : 'No GPU workload was detected during the stability test - ' + workloadReason;
    case 'unavailable':
      return workloadReason === null
        ? 'The stability test could not measure this GPU'
        : 'The stability test could not measure this GPU - ' + workloadReason;
    case 'warning': return 'The stability test finished with threshold warnings';
    case 'failed':
      return workloadReason === null
        ? 'The stability test failed'
        : 'The stability test failed - ' + workloadReason;
    case 'completed': return 'The stability test finished without a pass verdict';
    case 'passed': return 'The stability test passed';
    default:
      return workloadReason === null
        ? 'The stability test ended without a verdict'
        : 'The stability test ended without a verdict - ' + workloadReason;
  }
}

function reasonText(reason: unknown): string {
  const raw = reason instanceof Error ? reason.message
    : typeof reason === 'string' ? reason
      : '';
  return raw.trim().length > 0 ? raw : 'the host refused the run';
}

function sentence(text: string): string {
  const trimmed = text.trim();
  if (trimmed.length === 0) return '';
  return /[.!?]$/.test(trimmed) ? trimmed : trimmed + '.';
}
