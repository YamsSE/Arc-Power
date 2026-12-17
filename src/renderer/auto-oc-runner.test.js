import test from 'node:test';
import assert from 'node:assert/strict';
import { runAutoOc } from './auto-oc-runner.ts';
import { autoOcPlannedRows, autoOcPlannedSeconds } from './pure/auto-oc-progress.ts';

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

test('the progress budget reserves all three VRAM recovery rungs in addition to other axes', () => {
  assert.equal(autoOcPlannedRows(plan).retestRows, 5);
  assert.equal(autoOcPlannedSeconds(plan), 20 * 2 + 11 + 60 + 5 * 60);
});
