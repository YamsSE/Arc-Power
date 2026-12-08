// Arc Power - curve-only VF Undervolt runner (DOM-free).
//
// Walks k*, k*−1, ... downward, applies each curve, settles 3 s, runs an 8 s
// window, and keeps the lowest-voltage candidate that holds the stock clock
// inside the baseline noise band. Then one 60 s validation, one confirmation,
// and a saved/activated curve-only profile. No scalar voltage offset exists in
// this flow; the voltage effect is measured (gpuVoltageV) or derived from the
// stock curve mapping.

import type { VfCurvePoint } from './pure/vf-curve.ts';
import { vfCurveLiftCopy, vfIsVoltageOnlyWrite, vfRestoreMatches } from './pure/vf-scan.ts';
import {
  VF_UNDERVOLT_MAX_CANDIDATES, VF_UNDERVOLT_SETTLE_SEC, VF_UNDERVOLT_WINDOW_SEC,
  VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_TARGET_MV,
  buildVfUndervoltPlan, vfUndervoltCandidatesFor, vfUndervoltSessionSeconds,
} from './pure/vf-undervolt.ts';
import { AUTO_OC_VRAM_STEP_MHZ, AUTO_OC_VRAM_TARGET_MHZ, planVramStage, type AutoOcStageInput } from './pure/auto-oc.ts';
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
  gpuClockMhz?: number | null;
  vramClockMhz?: number | null;
  gpuVoltageV?: number | null;
  powerW?: number | null;
}

export interface VfUndervoltCapture {
  stock: VfCurvePoint[];
  live: VfCurvePoint[];
  range: { freqMinMhz: number; freqMaxMhz: number } | null;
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
  startSession(seconds: number): Promise<string>;
  pollSession(runId: string): Promise<VfUndervoltWindow | null>;
  cancelSession(runId: string): Promise<void>;
  applyCurve(curve: VfCurvePoint[], previous: VfCurvePoint[]): Promise<VfUndervoltApplyResult>;
  readCurve(): Promise<VfCurvePoint[]>;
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
  state: 'pending' | 'running' | 'passed' | 'failed' | 'skipped';
  detail: string;
  meanClockMhz: number | null;
  maxClockMhz: number | null;
  spreadMhz: number | null;
  measuredVoltageV: number | null;
  voltageDeltaMv: number | null;
  tempC: number | null;
  samples: number;
  artifactChecks: number;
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

function curveTop(curve: readonly VfCurvePoint[]): number | null {
  if (!curve.length) return null;
  return Math.max(...curve.map((point) => Number(point.freqMhz)));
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
    measuredVoltageV: null, voltageDeltaMv: null, tempC: null, samples: 0, artifactChecks: 0, curve: null,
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
  const diagnose = (input: { clocks: number[]; samples: number; checks: number }): string | null => {
    const last = lastWindow;
    if (!last) return 'the Stability session returned no sample.';
    if (last.wheaAvailable === false) return 'WHEA was unavailable, so the window is not verified.';
    if (Number(last.driverFaultCount ?? 0) > 0) return 'a Display driver fault occurred.';
    if ((last.state ?? '') === 'aborted') return 'the Stability session aborted.';
    if (Number(last.tdrCount ?? 0) > 0) return 'a TDR/device-removed event occurred.';
    if (Number(last.artifactErrorCount ?? 0) > 0) return 'a render-integrity mismatch occurred.';
    if (Number(last.wheaErrorCount ?? 0) > 0) return 'new WHEA records appeared.';
    if (Number(last.thresholdBreaches ?? 0) > 0) return 'a threshold was breached.';
    const temp = num(last.tempC);
    if (temp !== null && temp > abortC) return 'the GPU reached ' + temp + ' °C.';
    if (input.clocks.length === 0) return 'no clock samples were collected.';
    if (input.samples <= 0 || input.checks <= 0) return 'the window produced no sample/artifact proof.';
    return null;
  };
  const hardFailure = (): boolean => {
    const last = lastWindow;
    if (!last) return false;
    if (Number(last.driverFaultCount ?? 0) > 0 || Number(last.tdrCount ?? 0) > 0) return true;
    const reason = String(last.abortReason ?? '');
    return last.state === 'aborted'
      && (reason === 'tdr' || reason === 'driver-fault' || reason === 'sysman-reset-required');
  };
  const runWindow = async (seconds: number, label: string, soft = false): Promise<{
    meanClockMhz: number | null; maxClockMhz: number | null; spreadMhz: number | null;
    measuredVoltageV: number | null; tempC: number | null; samples: number; artifactChecks: number;
    fatal: string | null; hard: boolean; cancelled: boolean;
  }> => {
    const clocks: number[] = [];
    const volts: number[] = [];
    const temps: number[] = [];
    let baseSamples: number | null = null;
    let baseChecks: number | null = null;
    let samples = 0;
    let checks = 0;
    const deadline = api.now() + seconds * 1000;
    while (api.now() < deadline) {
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
      samples = Math.max(0, Number(sample.sampleCount ?? 0) - baseSamples);
      checks = Math.max(0, Number(sample.artifactChecks ?? 0) - baseChecks);
      if (state !== 'running') break;
    }
    const health = diagnose({ clocks, samples, checks });
    const hard = health ? hardFailure() : false;
    if (health && !soft) abort(label + ': ' + health);
    return {
      meanClockMhz: mean(clocks), maxClockMhz: max(clocks),
      spreadMhz: clocks.length > 1 ? Math.round((Math.max(...clocks) - Math.min(...clocks)) * 10) / 10 : null,
      measuredVoltageV: mean(volts), tempC: mean(temps), samples, artifactChecks: checks,
      fatal: health, hard, cancelled,
    };
  };
  const applyCurve = async (requested: VfCurvePoint[], previous: VfCurvePoint[], label: string): Promise<VfCurvePoint[] | null> => {
    const curve = clampCurve(requested, capture?.range ?? null);
    if (!validCurve(curve)) { abort('the built curve is not a valid native curve.'); return null; }
    if (vfIsVoltageOnlyWrite(curve, previous)) {
      abort('refusing "' + label + '": the payload changes only voltages and no per-point frequency.');
      return null;
    }
    await api.journal({ phase: 'applying', stage: 'vf', label, requested: curve, verified: null });
    const result = await api.applyCurve(curve, previous);
    if (!result.ok) {
      const detail = [result.code ?? 'no code', result.message ?? null].filter((part): part is string => !!part).join(': ');
      abort('the driver refused "' + label + '" (' + detail + ').');
      return null;
    }
    const readBack = result.readBackCurve ?? await api.readCurve().catch(() => null);
    if (!validCurve(readBack) || readBack.length !== curve.length) {
      abort('axis confusion: the read-back of "' + label + '" is not a valid curve.');
      return null;
    }
    const requestedTop = curveTop(curve) ?? 0;
    const readTop = curveTop(readBack) ?? 0;
    if (readTop > requestedTop + 50 || readTop < requestedTop - 50) {
      abort('axis confusion: the read-back top of "' + label + '" moved more than 50 MHz from the request.');
      return null;
    }
    await api.journal({ phase: 'soaking', stage: 'vf', label, requested: curve, verified: readBack });
    return readBack;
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
    sessionId = await api.startSession(vfUndervoltSessionSeconds(VF_UNDERVOLT_MAX_CANDIDATES, vramSteps.length));
    emit();

    const expectedSamples = Math.max(2, Math.floor((VF_UNDERVOLT_WINDOW_SEC * 1000) / pollMs) - 2);
    const firstBaseline = await (async (): Promise<VfUndervoltRowResult> => {
      rowState(0, { state: 'running', detail: 'Measuring the sustained baseline…' });
      const measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 1');
      if (measured.fatal) { rowState(0, { state: 'failed', ...measured }); throw new Error(measured.fatal); }
      if (measured.cancelled) { cancelled = true; rowState(0, { state: 'failed', ...measured }); throw new Error('cancelled'); }
      const spread = measured.spreadMhz ?? 0;
      status.rows[0] = {
        ...status.rows[0], ...measured, state: 'passed',
        label: 'Baseline (noise ±' + Math.round(spread) + ' MHz)',
        detail: 'Baseline window recorded.',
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
        voltageDeltaMv: null, tempC: null, samples: 0, artifactChecks: 0, curve: null,
      });
      rowState(1, { state: 'running', detail: 'Noise retry: measuring the baseline again…' });
      const measured = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'baseline 2');
      if (measured.fatal) { rowState(1, { state: 'failed', ...measured }); throw new Error(measured.fatal); }
      if (measured.cancelled) { cancelled = true; rowState(1, { state: 'failed', ...measured }); throw new Error('cancelled'); }
      status.rows[1] = {
        ...status.rows[1], ...measured, state: 'passed',
        label: 'Baseline 2 (noise retry)', detail: 'Noise retry recorded.',
      };
      secondBaseline = status.rows[1];
      emit();
    }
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

    type Best = { curve: VfCurvePoint[]; mean: number; deltaMv: number; measured: boolean; targetMv: number };
    const passing: Best[] = [];
    let best: Best | null = null;
    const retestCandidate = async (start: Best | null, live: VfCurvePoint[] | null): Promise<Best | null> => {
      let candidate = start;
      for (let attempt = 0; attempt < 3 && candidate; attempt += 1) {
        const reverted = await applyCurve(candidate.curve, live ?? capture!.live, 'step-back');
        if (!reverted || fatal) throw new Error(fatal ?? 'the UV step-back did not verify.');
        const label = 'UV −' + candidate.targetMv + ' mV';
        const row = status.rows.length;
        status.rows.push({
          id: 'retest-' + row, kind: 'validation', offset: null, vramMhz: null,
          label: 'Retest 60 s · ' + label, state: 'running', detail: '',
          meanClockMhz: null, maxClockMhz: null, spreadMhz: null, measuredVoltageV: null,
          voltageDeltaMv: candidate.deltaMv, tempC: null, samples: 0, artifactChecks: 0, curve: reverted,
        });
        const retest = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'retest', true);
        const holds = retest.meanClockMhz !== null && retest.meanClockMhz >= obs0 - band;
        const ok = !retest.fatal && !retest.cancelled && holds;
        status.rows[row] = {
          ...status.rows[row], ...retest, state: ok ? 'passed' : 'failed', curve: reverted,
          detail: retest.fatal ? retest.fatal
            : !holds ? 'The reverted candidate lost the stock clock during the 60 s retest.'
              : 'Retest held the stock clock.',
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
      const effective = await applyCurve(candidate.curve, live ?? capture.live, 'UV −' + candidate.targetMv + ' mV');
      if (!effective || fatal) { rowState(index, { state: 'failed', detail: fatal ?? 'the curve was not applied.' }); break; }
      await options.sleep(VF_UNDERVOLT_SETTLE_SEC * 1000);
      const window = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'UV −' + candidate.targetMv + ' mV', true);
      if (window.hard) {
        rowState(index, { ...window, state: 'failed', detail: window.fatal ?? 'a hard hardware event ended the UV walk.' });
        throw new Error(window.fatal ?? 'a hard hardware event ended the UV walk.');
      }
      if (window.fatal) {
        // Soft health (artifact/WHEA) is step-local. Revert exactly one
        // candidate and retest that tuple for 60 s; repeat one more step if
        // the retest fails, then continue to VRAM on the confirmed value.
        rowState(index, { ...window, state: 'failed', detail: window.fatal });
        const retestedBest = await retestCandidate(best, effective);
        if (!retestedBest) throw new Error('No reverted UV candidate held the 60 s retest.');
        best = retestedBest;
        stoppedByLimit = true;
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
      const passed = !window.fatal && !window.cancelled && maintains && delta !== null && delta > 0;
      status.rows[index] = {
        ...status.rows[index], ...window, curve: effective, voltageDeltaMv: delta,
        measuredVoltageV: measured ? window.measuredVoltageV : null,
        state: window.fatal || window.cancelled ? 'failed' : passed ? 'passed' : 'failed',
        detail: window.fatal ? window.fatal
          : !maintains ? 'Lost the stock clock by more than the noise band; the walk stops.'
            : delta === null ? 'No voltage effect could be measured or derived; the walk stops.'
              : delta <= 0 ? 'No voltage reduction; the walk stops.'
                : (() => {
                  const lift = vfCurveLiftCopy(stock, effective);
                  return (lift ? lift + '. ' : '')
                    + 'Held the stock clock at ' + Math.abs(delta) + ' mV less'
                    + (measured ? ' (measured)' : ' (derived)')
                    + (candidate.bestAvailable ? ' — best available step.' : '.')
                })(),
      };
      emit();
      if (window.fatal) { break; }
      if (window.cancelled) { cancelled = true; break; }
      if (!maintains || delta === null || delta <= 0) {
        // A clock-drop candidate also reverts one step and gets the 60 s
        // retest before the walk ends.
        const retestedBest = await retestCandidate(best, effective);
        if (!retestedBest) throw new Error('No reverted UV candidate held the 60 s retest.');
        best = retestedBest;
        stoppedByLimit = true;
        break;
      }
      // The walk goes k*, k*−1, ...: every passing candidate replaces the
      // previous one, so the DEEPEST passing candidate wins. A failure stops
      // the walk and leaves the previous (shallower) candidate in place.
      best = { curve: effective, mean: window.meanClockMhz as number, deltaMv: delta, measured, targetMv: candidate.targetMv };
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
    if (!best) throw new Error('No Undervolt candidate held the clock with a lower voltage.');
    if (cancelled) throw new Error('cancelled');
    if (fatal) throw new Error(fatal);

    // VRAM stage: same 25 MHz steps and 8 s windows as the other modes.
    const vramRowStart = baselineRows + VF_UNDERVOLT_MAX_CANDIDATES;
    const vramStock = Number(vramPlan.current ?? capture.vramMhz ?? 0);
    const vramStep = Math.max(1, Number(vramPlan.stepSize ?? AUTO_OC_VRAM_STEP_MHZ));
    let lastGoodVram = Number.isFinite(capture.vramMhz as number) ? capture.vramMhz as number : vramPlan.current;
    let vramStopped = false;
    if (vramSteps.length > 0) {
      if (!api.applyVram) {
        for (let offset = 0; offset < vramSteps.length; offset += 1) {
          rowState(vramRowStart + offset, { state: 'skipped', detail: 'VRAM writes are unavailable in this host.' });
        }
      } else {
        for (let offset = 0; offset < vramSteps.length; offset += 1) {
          if (options.isCancelled()) { cancelled = true; break; }
          const index = vramRowStart + offset;
          const step = vramSteps[offset];
          const priorGood = lastGoodVram;
          rowState(index, { state: 'running', vramMhz: step, detail: 'Applying VRAM ' + step + ' MHz…' });
          try {
            lastGoodVram = await api.applyVram(step);
          } catch (error) {
            rowState(index, { state: 'failed', vramMhz: step, detail: error instanceof Error ? error.message : String(error) });
            vramStopped = true;
            break;
          }
          await options.sleep(VF_UNDERVOLT_SETTLE_SEC * 1000);
          const window = await runWindow(VF_UNDERVOLT_WINDOW_SEC, 'VRAM ' + step, true);
          if (window.cancelled) { cancelled = true; break; }
          if (window.fatal) {
            // A soft VRAM failure reverts EXACTLY ONE step (the prior good)
            // and the combined validation still runs on that kept tuple.
            lastGoodVram = priorGood;
            if (priorGood !== null && priorGood !== step) {
              try { await api.applyVram(priorGood); } catch { /* the validation read-back will surface it */ }
            }
            rowState(index, { ...window, state: 'failed', vramMhz: step, detail: window.fatal });
            vramStopped = true;
            break;
          }
          lastGoodVram = step;
          rowState(index, { ...window, state: 'passed', vramMhz: step, detail: 'VRAM ' + step + ' MHz passed the 8 s window.' });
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
    const baseVram = lastGoodVram ?? vramStock;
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
          tempC: null, samples: 0, artifactChecks: 0, curve: null,
        });
        validationIndex = status.rows.length - 1;
      }
      rowState(validationIndex, {
        state: 'running', vramMhz: tuple.vram, curve: tuple.curve,
        detail: 'Validation 60 s on ' + tuple.vram + ' MHz VRAM…',
      });
      const live = await api.readCurve().catch(() => null);
      // The validation tuple may already be live after the UV walk/VRAM
      // step-back. Re-writing it would be a voltage-only/normalized write;
      // skip the curve write and validate the tuple as-is.
      const effective = live && vfRestoreMatches(live, tuple.curve)
        ? live
        : await applyCurve(tuple.curve, live ?? capture.live, 'validation');
      if (!effective || fatal) {
        rowState(validationIndex, { state: 'failed', detail: fatal ?? 'the curve was not applied.' });
        throw new Error(fatal ?? 'curve apply failed');
      }
      if (api.applyVram && lastGoodVram !== tuple.vram) {
        try { lastGoodVram = await api.applyVram(tuple.vram); } catch (error) {
          rowState(validationIndex, { state: 'failed', detail: error instanceof Error ? error.message : String(error) });
          throw new Error('the validation VRAM write failed.');
        }
      }
      const window = await runWindow(VF_UNDERVOLT_VALIDATION_SEC, 'validation', true);
      const holds = window.meanClockMhz !== null && window.meanClockMhz >= obs0 - band;
      const ok = !window.fatal && !window.cancelled && holds;
      rowState(validationIndex, {
        ...window, state: ok ? 'passed' : 'failed', curve: effective, vramMhz: tuple.vram,
        detail: window.fatal ? window.fatal
          : !holds ? 'Lost the stock clock during validation.'
            : 'Validation held the clock.' + laneNote(),
      });
      if (window.cancelled) { cancelled = true; throw new Error('cancelled'); }
      if (window.hard) throw new Error(window.fatal ?? 'a hard hardware event ended the validation.');
      if (ok) { validated = { curve: effective, vram: tuple.vram, best: tuple.best }; break; }
      lastFailure = window.fatal ?? 'the tuple did not hold the stock clock';
    }
    if (!validated) throw new Error('No tuning tuple held 60 s' + (lastFailure ? ': ' + lastFailure : '.'));

    const live = await api.readCurve().catch(() => null);
    if (!live || !vfRestoreMatches(live, validated.curve)) {
      throw new Error('the validated curve did not read back before save.');
    }
    const save = await api.saveProfile({
      curve: validated.curve,
      powerLimitW: capture.powerLimitW,
      vramMhz: validated.vram,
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
    status.claim = tuningFinishedUndervolt(validated.vram, validated.best.deltaMv);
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
        try {
          await api.restoreCurve(captured.stock);
          const live = await api.readCurve();
          curveOk = vfRestoreMatches(live, captured.stock);
        } catch { curveOk = false; }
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
        if (!curveOk) status.fatal = status.fatal ?? 'the VF curve did not read back as the captured stock curve.';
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
