import test from 'node:test';
import assert from 'node:assert/strict';
import { runAutoOc } from './auto-oc-runner.ts';
import { autoOcRetestPlan, hostVerdictOf } from './pure/auto-oc.ts';
import { autoOcPlannedRows, autoOcPlannedSeconds } from './pure/auto-oc-progress.ts';
import { dedupeRowCauses, formatRowFailure, hostReasonCause, hostRowCauses } from './pure/window-verdict.ts';

const plan = { soakSeconds: 20, abortTemperatureC: 85, stages: [
  { stage: 'core', label: 'Core', units: 'MHz', control: 'gpuFreqOffsetMhz', supported: true, skipReason: null, current: 0, steps: [25, 50], stepSize: 25, limit: 100, skipDetail: null, soakSeconds: 20 },
  { stage: 'vram', label: 'VRAM', units: 'MHz', control: 'vramFreqOffsetGts', supported: true, skipReason: null, current: 2400, steps: [2500], stepSize: 50, limit: 2500, skipDetail: null, soakSeconds: 8 },
] };
const baseline = { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 150, vramFreqOffsetGts: 2400 };

async function scenario(retests = ['passed'], options = {}) {
  let time = 0, seq = 0, vram = 2400, injected = false, retestCount = 0, restored = false, recoveryCoreApplies = 0, saved = 0;
  const runs = new Map(), states = [];
  const api = {
    journal: async () => {}, clearJournal: async () => {},
    applyControl: async (stage, value) => { if (stage === 'vram') vram = value; if (stage === 'core' && injected) recoveryCoreApplies++; },
    readVram: async () => options.missingReadback && injected ? null : vram,
    startSoak: async (seconds, startOptions) => {
      const validation = !!startOptions?.validation;
      const recovery = validation && injected;
      if (recovery && options.startFailure) throw new Error('test session unavailable');
      const id = String(++seq); runs.set(id, { seconds, validation, recovery, result: recovery ? retests[retestCount++] ?? 'tdr' : 'passed', polls: 0 }); return id;
    },
    pollSoak: async (id) => {
      const run = runs.get(id); if (!run) return null;
      run.polls++;
      const initialTdr = vram === 2500 && !run.validation && run.polls >= 3 && !injected;
      if (initialTdr) injected = true;
      const tdr = initialTdr || (run.recovery && run.result === 'tdr' && run.polls >= 3);
      const stale = run.recovery && (run.result === 'stale' || run.result === 'stale-tdr' || run.result === 'stale-tdr-early');
      const continuous = !run.validation && run.seconds >= 60;
      const terminal = tdr || (!stale && !continuous && run.polls >= 4);
      return { state: terminal ? (tdr ? 'aborted' : 'completed') : 'running', outcome: terminal ? (tdr ? 'tdr' : 'passed') : undefined,
        abortReason: tdr ? 'tdr' : null, tdrCount: tdr || (run.result === 'stale-tdr' && run.polls >= 3 && !run.lostEvidence) || (run.result === 'stale-tdr-early' && run.polls === 3) ? 1 : 0, sampleCount: stale ? 1 : run.polls, artifactChecks: stale ? 2 : run.polls * 2,
        artifactErrorCount: 0, thresholdBreaches: 0, driverFaultCount: 0, whea: { errorCount: 0 }, workloadUniqueBytes: run.polls * 2e12,
        workloadFramesInFlight: 3, vramAllocationComplete: true, metrics: { currentTempC: 60, vramTempC: 70, vramClockMhz: vram } };
    },
    cancelSoak: async (id) => { if (options.dropEvidenceOnCancel && runs.get(id)?.result === 'stale-tdr') runs.get(id).lostEvidence = true; }, restoreBaseline: async () => { restored = true; }, verifyBaseline: async () => options.verifiedRestore !== false,
    preserveCurve: async () => {}, restoreMode: async () => 'stock', setMode: async (mode) => mode,
    saveProfile: async () => { saved++; return { saved: true, activated: true, status: 'success' }; }, now: () => { time += 1000; return time; },
  };
  const status = await runAutoOc(plan, baseline, api, { isCancelled: () => options.cancelRecovery === true && states.some((s) => s.steps.some((r) => r.chip === 'retest' && r.state === 'soaking')), sleep: async () => {}, pollMs: 100,
    onStatus: (value) => states.push(structuredClone(value)), deferApply: options.immediate !== true });
  return { status, states, injected, retestCount, restored, recoveryCoreApplies, saved };
}

test('VRAM TDR recovery emits separate applying and soaking rows for its combined retest', async () => {
  const { status, states, injected, recoveryCoreApplies } = await scenario();
  assert.equal(injected, true);
  assert.ok(recoveryCoreApplies > 0, 'core must be verified again after the TDR');
  assert.equal(status.steps.find((row) => row.stage === 'vram' && row.value === 2500)?.outcome, 'tdr');
  for (const state of states.filter((entry) => entry.steps.some((row) => row.chip === 'retest' && row.state === 'applying'))) {
    assert.doesNotMatch(state.steps.find((row) => row.stage === 'vram' && row.value === 2500)?.detail ?? '', /restored|retested/i);
  }
  const observed = states.flatMap((state) => state.steps.filter((row) => row.chip === 'retest').map((row) => row.state));
  assert.ok(observed.includes('applying'));
  assert.ok(observed.includes('soaking'));
  assert.ok(status.steps.some((row) => row.chip === 'retest' && row.state === 'passed'));
});

test('each recovery rung can pass without losing the original failed row', async () => {
  for (let count = 1; count <= 3; count++) {
    const { status } = await scenario([...Array(count - 1).fill('tdr'), 'passed']);
    const rows = status.steps.filter((row) => row.chip === 'retest');
    assert.equal(rows.length, count);
    assert.equal(rows.at(-1).state, 'passed');
    assert.equal(status.steps.find((row) => row.stage === 'vram' && row.value === 2500)?.outcome, 'tdr');
  }
});

test('a passing recovery tuple retains deferred and immediate save semantics', async () => {
  const deferred = await scenario();
  const immediate = await scenario(['passed'], { immediate: true });
  assert.equal(deferred.saved, 0);
  assert.equal(deferred.status.resultReady, true);
  assert.equal(immediate.saved, 1);
  assert.equal(immediate.status.profileActivated, true);
});

test('a stale final rung is not attributed to the earlier TDR without current evidence', async () => {
  for (const [result, expected] of [['stale', 'workload-hung'], ['stale-tdr', 'tdr']]) {
    const { status, restored } = await scenario(['tdr', 'tdr', result]);
    assert.equal(status.failure?.outcome, expected);
    assert.equal(restored, true);
    assert.equal(status.steps.find((row) => row.stage === 'vram' && row.value === 2500)?.outcome, 'tdr');
  }
});

test('a later terminal poll cannot erase TDR evidence already seen in the stale window', async () => {
  const { status } = await scenario(['tdr', 'tdr', 'stale-tdr'], { dropEvidenceOnCancel: true });
  assert.equal(status.failure?.outcome, 'tdr');
});

test('a later running poll cannot erase TDR evidence seen earlier in this recovery window', async () => {
  const { status } = await scenario(['tdr', 'tdr', 'stale-tdr-early']);
  assert.equal(status.failure?.outcome, 'tdr');
});

test('start failures and missing readback are not reported as a verified recovery', async () => {
  const failure = await scenario(['passed'], { startFailure: true, verifiedRestore: false });
  assert.notEqual(failure.status.failure?.outcome, 'tdr');
  assert.equal(failure.status.restored, false);
  const missing = await scenario(['passed'], { missingReadback: true });
  assert.notEqual(missing.status.steps.find((row) => row.chip === 'retest')?.state, 'passed');
});

test('cancellation during the recovery soak does not claim a passing rung', async () => {
  const { status, restored } = await scenario(['passed'], { cancelRecovery: true });
  assert.equal(restored, true);
  assert.equal(status.steps.find((row) => row.chip === 'retest')?.state, 'skipped');
  assert.equal(status.phase, 'cancelled');
});

// ---------------------------------------------------------------------------
// Host failure taxonomy (verdictClass / verdictReasons) - fake API only.
// ---------------------------------------------------------------------------

const hostPlan = (steps = [25, 50]) => ({ soakSeconds: 20, abortTemperatureC: 85, stages: [
  { stage: 'core', label: 'Core offset', units: 'MHz', control: 'gpuFreqOffsetMhz', supported: true, skipReason: null, current: 0, steps, stepSize: 25, limit: 100, skipDetail: null, soakSeconds: 20 },
  { stage: 'vram', label: 'VRAM clock', units: 'MHz', control: 'vramFreqOffsetGts', supported: true, skipReason: 'excluded', current: 2400, steps: [], stepSize: 25, limit: 2500, skipDetail: 'VRAM overclock excluded - the current VRAM clock is kept unchanged.', soakSeconds: 8 },
] });

const hostRunning = (run) => ({
  state: 'running',
  sampleCount: run.polls, artifactChecks: run.polls * 2, artifactErrorCount: 0,
  thresholdBreaches: 0, tdrCount: 0, driverFaultCount: 0, whea: { errorCount: 0 },
  workloadUniqueBytes: run.polls * 2e12, workloadFramesInFlight: 3,
  vramAllocationComplete: true,
  metrics: { currentTempC: 60, vramTempC: 70, vramClockMhz: 2400 },
});

const hostTerminal = (patch = {}) => ({
  state: 'completed', outcome: 'passed',
  sampleCount: 5, artifactChecks: 10, artifactErrorCount: 0,
  thresholdBreaches: 0, tdrCount: 0, driverFaultCount: 0,
  whea: { errorCount: 0, baselineErrorCount: 0 },
  workloadUniqueBytes: 5e12, workloadFramesInFlight: 3, vramAllocationComplete: true,
  metrics: { currentTempC: 60, vramTempC: 70, vramClockMhz: 2400 },
  ...patch,
});

function hostRig(terminalFor = () => null) {
  let clock = 0;
  let seq = 0;
  let vram = 2400;
  const runs = new Map();
  const restores = [];
  const verifies = [];
  const saves = [];
  const journals = [];
  const cancellations = [];
  const api = {
    journal: async (entry) => { journals.push(entry); },
    clearJournal: async () => {},
    applyControl: async (stage, value) => { if (stage === 'vram') vram = value; },
    readVram: async () => vram,
    startSoak: async (seconds, options) => {
      const id = 'host-run-' + (++seq);
      runs.set(id, { id, seconds, validation: options?.validation === true, polls: 0 });
      return id;
    },
    pollSoak: async (id) => {
      const run = runs.get(id);
      if (!run) return null;
      run.polls += 1;
      return terminalFor(run, { vram, clock }) ?? hostRunning(run);
    },
    cancelSoak: async () => { cancellations.push(clock); },
    restoreBaseline: async () => { restores.push(1); },
    verifyBaseline: async () => { verifies.push(1); return true; },
    preserveCurve: async () => {},
    restoreMode: async () => 'stock',
    setMode: async (mode) => mode,
    saveProfile: async () => { saves.push(1); return { saved: true, activated: true, status: 'success' }; },
    now: () => { clock += 1; return clock; },
  };
  const options = {
    isCancelled: () => false,
    onStatus: () => {},
    sleep: async (ms) => { clock += Math.max(1, Number(ms) || 1); },
    pollMs: 100,
    deferApply: true,
  };
  return { api, options, restores, verifies, saves, journals, runs, cancellations };
}

test('VRAM 2450 to 2460 is verified as a ten MHz rung, not a 25 MHz no-movement', async () => {
  const vramPlan = hostPlan([25, 50]);
  vramPlan.stages[1] = { ...vramPlan.stages[1], skipReason: null, steps: [2450, 2460] };
  const rig = hostRig((run) => run.validation && run.polls >= 3 ? hostTerminal() : null);
  const status = await runAutoOc(vramPlan, baseline, rig.api, rig.options);
  const row = status.steps.find((step) => step.stage === 'vram' && step.value === 2460);
  assert.notEqual(row?.outcome, 'no-move');
  assert.equal(row?.state, 'passed');
});

test('OC cancels within one second of a fresh VRAM artifact', async () => {
  const vramPlan = hostPlan([25, 50]);
  vramPlan.stages[1] = { ...vramPlan.stages[1], skipReason: null, steps: [2425] };
  let eventAt = null, vramPolls = 0;
  const rig = hostRig((run, state) => {
    if (run.seconds >= 400 && state.vram === 2425 && ++vramPolls >= 3) {
      eventAt ??= state.clock;
      return { ...hostRunning(run), artifactErrorCount: 1 };
    }
    if (run.validation && run.polls >= 3) return hostTerminal();
    return null;
  });
  rig.options.pollMs = 100;
  await runAutoOc(vramPlan, baseline, rig.api, rig.options);
  assert.notEqual(eventAt, null);
  const cancelled = rig.cancellations.find((time) => time >= eventAt);
  assert.ok(cancelled !== undefined && cancelled - eventAt <= 1000, `event ${eventAt}, cancellations ${rig.cancellations}`);
});

/** Terminal only after the baseline poll, so the window has real deltas. */
const afterBaseline = (run, patch) => (run.validation && run.polls >= 3 ? hostTerminal(patch) : null);

test('a copy-engine-only benign warning is a noted pass, not a failed candidate', async () => {
  const rig = hostRig((run) => afterBaseline(run, {
    outcome: 'warning',
    verdictClass: 'benign',
    verdictReasons: [{ code: 'segment-copy-evidence', class: 'benign' }],
  }));
  const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
  assert.equal(status.validated, true);
  assert.equal(status.phase, 'completed');
  const rows = status.steps.filter((row) => row.finalValidation);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].state, 'passed');
  assert.match(rows[0].detail, /copy engine not measured/);
  assert.ok(rows[0].causes.some((cause) => cause.kind === 'host-measurement' && /copy engine/.test(cause.text)));
  assert.doesNotMatch(rows[0].detail, /cause unavailable/i);
  assert.equal(rig.saves.length, 0, 'deferred result keeps the tuple live');
});

test('an inconclusive window stops the ladder after the first candidate and restores', async () => {
  const scenarios = [
    ['no artifact checks', { artifactChecks: 0, verdictReasons: [{ code: 'artifact-checks-zero', class: 'inconclusive' }] }],
    ['stale samples', { verdictReasons: [{ code: 'fresh-ratio-low', class: 'inconclusive' }] }],
    ['missing telemetry', { metrics: {}, verdictReasons: [{ code: 'missing-metrics', class: 'inconclusive' }] }],
    ['incomplete allocation', { vramAllocationComplete: false, verdictReasons: [{ code: 'allocation-incomplete', class: 'inconclusive' }] }],
  ];
  const details = new Set();
  for (const [label, patch] of scenarios) {
    const rig = hostRig((run) => afterBaseline(run, { outcome: 'warning', verdictClass: 'inconclusive', ...patch }));
    const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
    const rows = status.steps.filter((row) => row.finalValidation);
    assert.equal(rows.length, 1, label + ': the ladder never steps down');
    assert.equal(rows[0].state, 'unverified', label);
    assert.equal(status.validated, false, label);
    assert.equal(status.finalValidatedMhz, null, label);
    assert.equal(status.keptMessage ?? null, null, label);
    assert.equal(rig.restores.length, 1, label + ': the pre-sweep tuple is restored');
    assert.equal(status.phase, 'failed', label);
    assert.match(status.message, /not verified/i, label);
    assert.doesNotMatch(status.message, /validated|failed/i, label);
    assert.ok(rows[0].causes?.length, label + ': a named cause');
    assert.notEqual(rows[0].causes[0].kind, 'other', label);
    assert.doesNotMatch(rows[0].detail, /cause unavailable/i, label);
    details.add(rows[0].detail);
  }
  assert.equal(details.size, scenarios.length, 'the no-VRAM rows never repeat one generic warning');
});

test('setting-class artifact/threshold still steps the validation ladder down', async () => {
  const cases = [
    ['artifact', hostTerminal({ outcome: 'artifact', artifactErrorCount: 1, verdictClass: 'setting', verdictReasons: [{ code: 'artifact', class: 'setting' }] })],
    ['threshold', hostTerminal({ outcome: 'warning', thresholdBreaches: 1, verdictClass: 'setting', verdictReasons: [{ code: 'threshold', class: 'setting' }] })],
  ];
  for (const [label, first] of cases) {
    const queue = [first, hostTerminal({})];
    const rig = hostRig((run) => (run.validation && run.polls >= 3 ? queue.shift() ?? hostTerminal({}) : null));
    const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
    const rows = status.steps.filter((row) => row.finalValidation);
    assert.equal(rows.length, 2, label);
    assert.equal(rows[0].state, 'failed', label);
    assert.equal(rows[1].state, 'passed', label);
    assert.equal(status.validated, true, label);
    assert.equal(status.finalValidatedMhz, 25, label);
  }
});

test('an inconclusive first VRAM step falls back to baseline and validates the retained tuple', async () => {
  // Two core steps keep the ramp session (120 s) distinct from the combined
  // validation session (90 s), so the fake terminal targets only the VRAM step.
  const vramPlan = hostPlan([25, 50]);
  vramPlan.stages[1] = { ...vramPlan.stages[1], skipReason: null, steps: [2425] };
  const rig = hostRig((run) => run.seconds >= 400 && run.polls >= 10
    ? hostTerminal({ outcome: 'warning', sampleCount: 100, artifactChecks: 200, verdictClass: 'inconclusive', verdictReasons: [{ code: 'fresh-ratio-low', class: 'inconclusive' }] })
    : run.validation && run.polls >= 3 ? hostTerminal() : null);
  const status = await runAutoOc(vramPlan, baseline, rig.api, rig.options);
  const row = status.steps.find((step) => step.stage === 'vram');
  assert.equal(row?.state, 'unverified');
  assert.equal(status.validated, true);
  assert.equal(status.vramEffectiveMhz, 2400);
  assert.equal(rig.restores.length, 0);
  assert.equal(status.phase, 'completed');
  assert.match(status.stages.find((stage) => stage.stage === 'vram')?.detail ?? '', /unverified|inconclusive/i);
  assert.ok(status.steps.some((step) => step.finalValidation && step.state === 'passed'));
});

test('a benign combined-validation warning is kept with a note', async () => {
  const vramPlan = hostPlan([25, 50]);
  vramPlan.stages[1] = { ...vramPlan.stages[1], skipReason: null, steps: [2425] };
  const rig = hostRig((run) => run.seconds === 90 && run.polls >= 3
    ? hostTerminal({ outcome: 'warning', verdictClass: 'benign', verdictReasons: [{ code: 'segment-copy-evidence', class: 'benign' }] })
    : null);
  const status = await runAutoOc(vramPlan, baseline, rig.api, rig.options);
  const row = status.steps.find((step) => step.chip === 'validation');
  assert.equal(row?.state, 'passed');
  assert.match(row?.detail ?? '', /copy engine not measured/);
  assert.match(status.keptMessage ?? '', /host note/);
  assert.equal(status.validated, true);
  assert.equal(status.phase, 'completed');
});

test('a legacy host without a class keeps the existing step-down behavior', async () => {
  const queue = [
    hostTerminal({ outcome: 'artifact', artifactErrorCount: 1 }),
    hostTerminal({}),
  ];
  const rig = hostRig((run) => (run.validation && run.polls >= 3 ? queue.shift() ?? hostTerminal({}) : null));
  const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
  const rows = status.steps.filter((row) => row.finalValidation);
  assert.equal(rows.length, 2);
  assert.equal(status.validated, true);
  assert.equal(status.finalValidatedMhz, 25);
});

test('fatal host evidence still aborts and restores', async () => {
  const cases = [
    ['TDR', () => hostTerminal({ state: 'aborted', outcome: 'tdr', abortReason: 'tdr', tdrCount: 1 })],
    ['WHEA', () => hostTerminal({ state: 'aborted', outcome: 'whea', abortReason: 'whea', whea: { errorCount: 1, baselineErrorCount: 0 } })],
    ['driver fault', () => hostTerminal({ state: 'aborted', outcome: 'driver-fault', abortReason: 'driver-fault', driverFaultCount: 1 })],
    ['Sysman reset', () => hostTerminal({ state: 'aborted', outcome: 'failed', abortReason: 'sysman-reset-required' })],
  ];
  for (const [label, terminal] of cases) {
    const rig = hostRig((run) => (run.validation && run.polls >= 3 ? terminal() : null));
    const status = await runAutoOc(hostPlan([25]), baseline, rig.api, rig.options);
    assert.ok(rig.restores.length >= 1, label + ': restore attempted');
    assert.notEqual(status.phase, 'completed', label);
    assert.equal(status.validated, false, label);
  }
});

test('a WebView2 render fault is an inconclusive render-fault stop, not a driver abort', async () => {
  const rig = hostRig((run) => afterBaseline(run, {
    state: 'aborted', outcome: 'driver-fault', abortReason: 'driver-fault', driverFaultCount: 0,
    renderFaults: [{ kind: 'gpu-process-exited', at: 10, runId: 'host-run-2' }],
  }));
  const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
  const row = status.steps.find((step) => step.finalValidation);
  assert.equal(row?.state, 'unverified');
  assert.equal(status.validated, false);
  assert.equal(status.keptMessage ?? null, null);
  assert.equal(rig.restores.length, 1);
  assert.match(status.message, /not verified/i);
  assert.doesNotMatch(status.message, /validated|failed/i);
  assert.ok(row?.causes?.some((cause) => /UI process fault/.test(cause.text ?? '')), 'the row names the render fault');
  assert.equal(row?.causes?.some((cause) => cause.kind === 'other'), false);
});

test('a real Display driver fault stays fatal', async () => {
  const rig = hostRig((run) => afterBaseline(run, {
    state: 'aborted', outcome: 'driver-fault', abortReason: 'driver-fault', driverFaultCount: 1,
    verdictClass: 'fatal', verdictReasons: [{ code: 'driver-fault', class: 'fatal' }],
  }));
  const status = await runAutoOc(hostPlan(), baseline, rig.api, rig.options);
  const row = status.steps.find((step) => step.finalValidation);
  assert.notEqual(row?.state, 'unverified');
  assert.equal(status.validated, false);
  assert.equal(rig.restores.length, 1);
  assert.match(status.message, /Aborted/i);
});

test('host reasons become named row causes and only an unknown code is "other"', () => {
  assert.deepEqual(hostReasonCause({ code: 'fresh-ratio-low' }), { kind: 'host-measurement', text: 'Unverified: stale samples' });
  assert.deepEqual(hostReasonCause({ code: 'artifact' }), { kind: 'artifact', text: 'Failed: artifact mismatch' });
  assert.deepEqual(hostReasonCause({ code: 'mystery-code' }), { kind: 'other', text: 'mystery-code' });
  const causes = hostRowCauses([
    { code: 'segment-copy-evidence', class: 'benign' },
    { code: 'artifact', class: 'setting' },
  ], 'setting');
  assert.deepEqual(causes, [{ kind: 'artifact', text: 'Failed: artifact mismatch' }], 'only the highest-class reason on the row');
  const deduped = dedupeRowCauses([{ kind: 'tdr' }, { kind: 'tdr' }, { kind: 'tdr', text: 'x' }]);
  assert.equal(deduped.length, 2);
  const formatted = formatRowFailure('Core offset', 'unverified', [
    { kind: 'host-measurement', text: 'Unverified: stale samples' },
    { kind: 'host-measurement', text: 'Unverified: stale samples' },
  ], 'raw detail');
  assert.match(formatted.text, /Unverified: stale samples/);
  assert.doesNotMatch(formatted.text, /cause unavailable/);
  assert.match(formatted.detail, /raw detail/);
});

test('hostVerdictOf takes the higher of the declared class and its reasons', () => {
  assert.equal(hostVerdictOf(null), null);
  assert.equal(hostVerdictOf({}), null);
  assert.equal(hostVerdictOf({ verdictClass: 'benign' }), 'benign');
  assert.equal(hostVerdictOf({ verdictClass: 'benign', verdictReasons: [{ code: 'x', class: 'fatal' }] }), 'fatal');
  assert.equal(hostVerdictOf({ verdictReasons: [{ code: 'x', class: 'setting' }, { code: 'y', class: 'inconclusive' }] }), 'inconclusive');
  assert.equal(hostVerdictOf({ verdictClass: 'weird', verdictReasons: [{ code: 'x', class: 'weird' }] }), null);
});

test('the progress budget reserves all three VRAM recovery rungs in addition to other axes', () => {
  // R10: a VRAM plan reserves its three escalation rungs; the no-VRAM plan
  // reserves none of them, and an explicit crash-recovery retest reserves one.
  assert.equal(autoOcPlannedRows(plan).retestRows, 3);
  assert.equal(autoOcPlannedSeconds(plan), 20 * 2 + 11 + 60 + 3 * 60);
  const noVram = { ...plan, stages: [plan.stages[0], { ...plan.stages[1], skipReason: 'excluded', steps: [] }] };
  assert.equal(autoOcPlannedRows(noVram).retestRows, 0, 'no VRAM stage emits no recovery rungs');
  assert.equal(autoOcPlannedSeconds(noVram), 20 * 2 + 60);
  assert.equal(autoOcPlannedRows(plan, true).retestRows, 4, 'an explicit retest reserves its one row on top');
  const retestPlan = autoOcRetestPlan(plan, 50);
  assert.equal(autoOcPlannedRows(retestPlan).retestRows, 0, 'the retest plan carries no VRAM stage');
  assert.equal(autoOcPlannedRows(retestPlan, true).retestRows, 1, 'the explicit crash-recovery retest reserves exactly one row');
});
