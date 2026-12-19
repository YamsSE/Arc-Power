import test from 'node:test';
import assert from 'node:assert/strict';
import { runAutoOc } from './auto-oc-runner.ts';
import { autoOcRetestPlan } from './pure/auto-oc.ts';
import { autoOcPlannedRows } from './pure/auto-oc-progress.ts';

// In-memory runner harness: no host, GPU, window or process is touched.
function rig() {
  let clock = 0;
  let seq = 0;
  const started = [];
  const controls = [];
  const journals = [];
  const curveWrites = [];
  const polls = new Map();
  const counts = { clears: 0, saves: 0 };
  const api = {
    journal: async (entry) => { journals.push(entry); },
    clearJournal: async () => { counts.clears += 1; },
    applyControl: async (stage, value) => { controls.push([stage, value]); },
    applyVerifiedCurve: async (curve) => { curveWrites.push(curve.map((point) => ({ ...point }))); },
    startSoak: async (seconds, options) => {
      const id = 'fake-soak-' + (++seq);
      started.push({ id, seconds, options: options ?? null });
      polls.set(id, 0);
      return id;
    },
    pollSoak: async (id) => {
      const count = (polls.get(id) ?? 0) + 1;
      polls.set(id, count);
      const evidence = {
        sampleCount: count,
        artifactChecks: count * 2,
        workloadUniqueBytes: count * 1_000_000_000_000,
        vramAllocationComplete: true,
        thresholdBreaches: 0, tdrCount: 0, artifactErrorCount: 0,
        whea: { errorCount: 0, baselineErrorCount: 0 },
      };
      if (count < 3) return { state: 'running', ...evidence, metrics: { currentTempC: 60 } };
      return { state: 'completed', outcome: 'passed', ...evidence, metrics: { currentTempC: 61 } };
    },
    cancelSoak: async () => {},
    restoreBaseline: async () => {},
    verifyBaseline: async () => true,
    restoreMode: async () => 'stock',
    setMode: async (mode) => mode,
    saveProfile: async () => { counts.saves += 1; return { saved: true, activated: true, status: 'ok' }; },
    now: () => clock,
  };
  const options = (retest) => ({
    isCancelled: () => false,
    onStatus: () => {},
    sleep: async (ms) => { clock += Math.max(1, Number(ms) || 1); },
    pollMs: 1,
    onAbort: 'none',
    deferApply: true,
    retest,
  });
  return { api, options, started, controls, journals, curveWrites, counts };
}

const baseline = { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 150, vramFreqOffsetGts: 2400 };

test('a core retest runs exactly ONE 60 s validation and re-applies the verified offset', async () => {
  const r = rig();
  const plan = autoOcRetestPlan(null, 75);
  const final = await runAutoOc(plan, baseline, r.api, r.options({ coreMhz: 75 }));
  assert.equal(r.started.length, 1, 'one click starts exactly one validation run');
  assert.equal(r.started[0].seconds, 60);
  assert.equal(r.started[0].options?.validation, true, 'it is the existing validation start');
  assert.deepEqual(r.controls, [['core', 75]]);
  assert.equal(r.controls.some(([stage]) => stage === 'vram'), false, 'a retest never writes VRAM');
  assert.equal(r.curveWrites.length, 0);
  assert.equal(final.validated, true);
  assert.equal(final.resultReady, true, 'the validated tuple goes to the result fly-in');
  assert.equal(final.phase, 'completed');
  assert.equal(final.profile?.gpuFreqOffsetMhz, 75);
  assert.equal(r.journals.some((entry) => entry.stage === 'core'), true);
  // The retest plan reserves only what the retest can emit: no pending rows or
  // stages are left behind, so the dial cannot end at a fraction of a sweep.
  assert.equal(autoOcPlannedRows(plan).total, 1);
  assert.equal(final.steps.some((step) => step.state === 'pending' || step.state === 'running'), false);
  assert.equal(final.stages.some((stage) => stage.state === 'pending' || stage.state === 'running'), false);
  // The result fly-in owns the journal on the core path.
  assert.equal(r.counts.clears, 0);
});

test('a verified-0 MHz core retest is still a success: the validation decides, not "improvement"', async () => {
  const r = rig();
  const final = await runAutoOc(autoOcRetestPlan(null, 0), baseline, r.api, r.options({ coreMhz: 0 }));
  assert.equal(r.started.length, 1);
  assert.equal(final.validated, true);
  assert.equal(final.resultReady, true);
});

test('a VF retest re-applies the verified curve and validates once', async () => {
  const r = rig();
  const curve = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
  const final = await runAutoOc(autoOcRetestPlan(null, 0), baseline, r.api, r.options({ coreMhz: 0, vfCurve: curve }));
  assert.deepEqual(r.curveWrites, [curve], 'the verified curve is the tuple under test');
  assert.equal(r.started.length, 1);
  assert.equal(r.started[0].seconds, 60);
  assert.equal(r.started[0].options?.validation, true);
  assert.equal(final.validated, true);
  // A curve-less core profile is never offered or saved for a VF retest: the
  // curve is the result, it stays live, and the journal is cleared by the run.
  assert.equal(final.resultReady, false);
  assert.equal(final.profile, null);
  assert.equal(r.counts.saves, 0);
  assert.equal(r.counts.clears, 1);
  assert.equal(final.journalCleared, true);
  assert.match(final.keptMessage, /verified VF curve held the 60 s validation and remains live/);
  assert.equal(final.steps.some((step) => step.state === 'pending' || step.state === 'running'), false);
  assert.equal(final.stages.some((stage) => stage.state === 'pending' || stage.state === 'running'), false);
});

test('an inconclusive VF retest validation stops, restores and claims nothing', async () => {
  const r = rig();
  let restores = 0;
  let polls = 0;
  r.api.restoreBaseline = async () => { restores += 1; };
  r.api.pollSoak = async () => {
    polls += 1;
    const base = {
      sampleCount: polls, artifactChecks: polls * 2, artifactErrorCount: 0,
      thresholdBreaches: 0, tdrCount: 0, driverFaultCount: 0,
      whea: { errorCount: 0, baselineErrorCount: 0 },
      workloadUniqueBytes: polls * 1e12, vramAllocationComplete: true,
      metrics: { currentTempC: 60 },
    };
    if (polls < 3) return { state: 'running', ...base };
    return {
      state: 'completed', outcome: 'warning', ...base,
      verdictClass: 'inconclusive',
      verdictReasons: [{ code: 'fresh-ratio-low', class: 'inconclusive' }],
    };
  };
  const curve = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
  const final = await runAutoOc(autoOcRetestPlan(null, 0), baseline, r.api, r.options({ coreMhz: 0, vfCurve: curve }));
  assert.equal(final.validated, false);
  assert.equal(final.resultReady, false);
  assert.notEqual(final.phase, 'completed');
  assert.equal(restores, 1);
  assert.match(final.message, /not verified/i);
  assert.doesNotMatch(final.message, /validated|failed/i);
  const row = final.steps.find((step) => step.chip === 'retest');
  assert.equal(row?.state, 'unverified');
  assert.ok(row?.causes?.length);
  assert.notEqual(row?.causes?.[0]?.kind, 'other');
});

test('a benign VF retest validation stays live with a note', async () => {
  const r = rig();
  let polls = 0;
  r.api.pollSoak = async () => {
    polls += 1;
    const base = {
      sampleCount: polls, artifactChecks: polls * 2, artifactErrorCount: 0,
      thresholdBreaches: 0, tdrCount: 0, driverFaultCount: 0,
      whea: { errorCount: 0, baselineErrorCount: 0 },
      workloadUniqueBytes: polls * 1e12, vramAllocationComplete: true,
      metrics: { currentTempC: 60 },
    };
    if (polls < 3) return { state: 'running', ...base };
    return {
      state: 'completed', outcome: 'warning', ...base,
      verdictClass: 'benign',
      verdictReasons: [{ code: 'segment-copy-evidence', class: 'benign' }],
    };
  };
  const curve = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
  const final = await runAutoOc(autoOcRetestPlan(null, 0), baseline, r.api, r.options({ coreMhz: 0, vfCurve: curve }));
  assert.equal(final.validated, true);
  assert.equal(final.phase, 'completed');
  assert.match(final.message, /benign condition/);
  assert.match(final.message, /copy engine not measured/);
  const row = final.steps.find((step) => step.chip === 'retest');
  assert.equal(row?.state, 'passed');
  assert.ok(row?.causes?.some((cause) => cause.kind === 'host-measurement'));
});

test('a failed retest validation restores the pre-retest tuple and claims nothing', async () => {
  const r = rig();
  let restores = 0;
  r.api.restoreBaseline = async () => { restores += 1; };
  r.api.pollSoak = async () => ({
    state: 'aborted', outcome: 'failed', abortReason: 'artifact-error',
    sampleCount: 4, artifactChecks: 4, artifactErrorCount: 1, tdrCount: 0,
    whea: { errorCount: 0, baselineErrorCount: 0 }, metrics: { currentTempC: 60 },
  });
  const final = await runAutoOc(autoOcRetestPlan(null, 75), baseline, r.api, r.options({ coreMhz: 75 }));
  assert.equal(final.validated, false);
  assert.equal(final.resultReady, false);
  assert.notEqual(final.phase, 'completed');
  assert.equal(restores, 1, 'a failed retest never keeps its tuple');
});
