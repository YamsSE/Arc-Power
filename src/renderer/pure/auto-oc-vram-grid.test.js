import test from 'node:test';
import assert from 'node:assert/strict';
import { buildAutoOcStagedPlan, planVramStage } from './auto-oc.ts';

test('VRAM ladder uses the capped requested ladder on an aligned device grid', () => {
  const plan = planVramStage({ supported: true, current: 2375, range: { min: 2000, max: 2600, step: 5 } });
  assert.deepEqual(plan.steps, [2400, 2425, 2450, 2460, 2470, 2480, 2490, 2500]);
});

test('VRAM ladder excludes a min-anchored rung that native snapping would move', () => {
  const plan = planVramStage({ supported: true, current: 2301, range: { min: 2301, max: 2601, step: 10 } });
  assert.deepEqual(plan.steps, []);
  assert.match(plan.skipDetail ?? '', /2391.*2390|native.*snap/i);
  assert.deepEqual(plan.unusableRungs[0], { requested: 2400, mapped: 2391, native: 2390, reason: 'Native snap changes the device-grid target.' });
  assert.match(plan.note ?? '', /requested 2400 MHz maps to 2391 MHz.*setter would emit 2390 MHz/);
});

test('VRAM note is absent when every rung is usable', () => {
  const plan = planVramStage({ supported: true, current: 2375, range: { min: 2000, max: 2600, step: 5 } });
  assert.equal(plan.note, null);
  assert.deepEqual(plan.unusableRungs, []);
});

test('VRAM native GTS conversion deduplicates device-grid targets and respects cap', () => {
  const plan = buildAutoOcStagedPlan({ controls: { vramFreqOffset: true }, ranges: {
    vramFreqOffsetGts: { min: 2, max: 2.6, step: 0.025, units: 'GTS' },
  } }, { vramFreqOffsetGts: 2.375 });
  assert.deepEqual(plan.stages.find((stage) => stage.stage === 'vram').steps, [2400, 2425, 2450, 2475, 2500]);
});

test('VRAM capabilities reject missing units and invalid device steps', () => {
  for (const range of [{ min: 2000, max: 2600, step: 5 }, { min: 2000, max: 2600, step: 0, units: 'MHz' }]) {
    const plan = buildAutoOcStagedPlan({ controls: { vramFreqOffset: true }, ranges: { vramFreqOffsetGts: range } }, { vramFreqOffsetGts: 2375 });
    assert.deepEqual(plan.stages.find((stage) => stage.stage === 'vram').steps, []);
  }
});
