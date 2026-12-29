import test from 'node:test';
import assert from 'node:assert/strict';
import { AUTO_OC_FINAL_VALIDATION_STEP_DOWNS } from './auto-oc.ts';
import {
  autoOcCredit, autoOcDialState, autoOcDisplayTotal, autoOcPlannedRows, autoOcStepText,
} from './auto-oc-progress.ts';

// Pure fixtures: no host, GPU, DOM or process is touched.
function stage(name, steps, soakSeconds = 20) {
  return {
    stage: name,
    label: name,
    units: name === 'pl' ? 'W' : name === 'voltage' ? 'V' : 'MHz',
    control: name === 'pl' ? 'powerLimitW'
      : name === 'voltage' ? 'gpuVoltOffsetV'
        : name === 'vram' ? 'vramFreqOffsetGts' : 'gpuFreqOffsetMhz',
    supported: true, skipReason: null, current: 0, steps,
    stepSize: 25, limit: 100, skipDetail: null, soakSeconds,
  };
}
const planOf = (...stages) => ({ stages, soakSeconds: 20, abortTemperatureC: 85 });

test('a no-VRAM plan reserves no retest rows: the denominator is the emittable rows', () => {
  const plan = planOf(stage('pl', [150]), stage('voltage', [0.03]), stage('core', [25, 50]));
  const rows = autoOcPlannedRows(plan);
  assert.equal(rows.retestRows, 0, 'without VRAM no escalation rung or core-failure retest is reserved');
  assert.equal(rows.stageRows, 4);
  assert.equal(rows.validationRows, 1 + AUTO_OC_FINAL_VALIDATION_STEP_DOWNS);
  assert.equal(rows.windowRetryRows, 2);
  assert.equal(rows.total, 4 + 1 + AUTO_OC_FINAL_VALIDATION_STEP_DOWNS + 2);

  const skippedVram = autoOcPlannedRows(planOf(stage('core', [25]), { ...stage('vram', [2500]), skipReason: 'unsupported' }));
  assert.equal(skippedVram.retestRows, 0, 'a skipped VRAM stage reserves nothing');
  assert.equal(skippedVram.validationRows, 1 + AUTO_OC_FINAL_VALIDATION_STEP_DOWNS);
});

test('a VRAM plan keeps 3 retest slots', () => {
  const rows = autoOcPlannedRows(planOf(stage('core', [25, 50]), stage('vram', [2500], 8)));
  assert.equal(rows.retestRows, 3);
  assert.equal(rows.total, 3 + 1 + 3);
});

test('a crash-recovery retest plan reserves 1', () => {
  // The retest plan shape: one core validation, every sweep stage skipped.
  const plan = planOf(
    { ...stage('pl', []), supported: false, skipReason: 'excluded' },
    { ...stage('voltage', []), supported: false, skipReason: 'excluded' },
    stage('core', []),
    { ...stage('vram', []), supported: false, skipReason: 'excluded' },
  );
  assert.equal(autoOcPlannedRows(plan).retestRows, 0);
  const rows = autoOcPlannedRows(plan, true);
  assert.equal(rows.retestRows, 1);
  assert.equal(rows.total, 1, 'the dynamic denominator safeguard still floors the total at 1');
});

test('a terminal run shows resolved/resolved, not the planned upper bound', () => {
  for (const phase of ['completed', 'failed', 'cancelled']) {
    assert.equal(autoOcDisplayTotal(12, 17, phase), 12);
    assert.equal(autoOcStepText(12, autoOcDisplayTotal(12, 17, phase)), '12 / 12 steps');
  }
  assert.equal(autoOcDisplayTotal(0, 17, 'failed'), 1, 'a terminal run with no rows still reads 0 / 1');
});

test('a non-terminal run keeps the planned total', () => {
  for (const phase of ['running', 'restoring', null, undefined]) {
    assert.equal(autoOcDisplayTotal(12, 17, phase), 17);
  }
  assert.equal(autoOcStepText(12, autoOcDisplayTotal(12, 17, 'running')), '12 / 17 steps');
});

test('a soaking row drives the shared "Testing … / Window in progress" caption', () => {
  const state = autoOcDialState({
    running: true, cancelled: false, preview: false, gateEnabled: true, gateReason: '',
    refusal: null, message: '',
    status: {
      phase: 'running', applied: false, message: '', failure: null, activeIndex: 0,
      steps: [{ stage: 'vram', value: 2425, state: 'soaking', label: 'VRAM 2425 MHz' }],
    },
  });
  assert.equal(state.head, 'Testing VRAM 2425 MHz');
  assert.equal(state.sub, 'Window in progress');
});

test('the 99 % credit cap is unchanged', () => {
  const held = autoOcCredit({ resolved: 17, total: 17, activeFraction: 0, applied: false });
  assert.equal(held.percent, 99);
  assert.ok(held.fraction <= 0.999);
  assert.equal(autoOcCredit({ resolved: 17, total: 17, activeFraction: 0, applied: true }).percent, 100);
});
