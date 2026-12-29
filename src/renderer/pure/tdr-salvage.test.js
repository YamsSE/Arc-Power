import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TDR_SALVAGE_SETTLE_MS, awaitTdrRecovery, classifyTdrRecovery, tdrSalvageCapNote,
} from './tdr-salvage.ts';

const safePolicy = { state: 'safe', code: null, rebootPending: false, effective: null, observed: null, reasons: [], detail: '' };
const probe = (over = {}) => ({ devicePresent: true, workerBusy: false, tdrPolicy: safePolicy, ...over });

test('a busy recovery worker or an absent device is WAITING, never a retest', () => {
  assert.equal(classifyTdrRecovery(probe({ workerBusy: true })).state, 'waiting');
  assert.equal(classifyTdrRecovery(probe({ devicePresent: false })).state, 'waiting');
  assert.equal(classifyTdrRecovery(probe({ settingsReadable: false })).state, 'waiting');
});

test('recovery is only proven with a present device, idle worker and a known safe TDR policy', () => {
  assert.deepEqual(classifyTdrRecovery(probe()), { state: 'recovered' });
  assert.equal(classifyTdrRecovery(probe({ tdrPolicy: null })).state, 'blocked');
  assert.equal(classifyTdrRecovery(probe({ tdrPolicy: { ...safePolicy, state: 'unknown' } })).state, 'blocked');
  assert.equal(classifyTdrRecovery(probe({ tdrPolicy: { ...safePolicy, state: 'unsafe' } })).state, 'blocked');
  assert.equal(classifyTdrRecovery(probe({ tdrPolicy: { ...safePolicy, rebootPending: true } })).state, 'blocked');
  assert.equal(classifyTdrRecovery(null).state, 'blocked');
});

test('the wait settles first, polls while recovery is in progress and stops when proven', async () => {
  const probes = [
    probe({ workerBusy: true }),
    probe({ devicePresent: false }),
    probe(),
  ];
  const sleeps = [];
  let clock = 0;
  const result = await awaitTdrRecovery({
    probe: async () => probes.shift() ?? probe(),
    sleep: async (ms) => { sleeps.push(ms); },
    now: () => (clock += 1000),
    pollMs: 250,
  });
  assert.deepEqual(result, { recovered: true, reason: null });
  assert.equal(sleeps[0], TDR_SALVAGE_SETTLE_MS);
  assert.deepEqual(sleeps.slice(1), [250, 250]);
});

test('the wait gives up at the deadline and reports why', async () => {
  let clock = 0;
  let calls = 0;
  const result = await awaitTdrRecovery({
    probe: async () => { calls += 1; return probe({ workerBusy: true }); },
    sleep: async () => {},
    now: () => (clock += 10000),
    timeoutMs: 20000,
  });
  assert.equal(result.recovered, false);
  assert.match(result.reason, /timed out.*recovery worker/i);
  assert.ok(calls >= 2);
});

test('a blocked policy ends the wait without another poll', async () => {
  let calls = 0;
  const result = await awaitTdrRecovery({
    probe: async () => { calls += 1; return probe({ tdrPolicy: null }); },
    sleep: async () => {},
    now: () => 0,
  });
  assert.deepEqual(result, { recovered: false, reason: 'the TDR policy state is unknown' });
  assert.equal(calls, 1);
});

test('the cap note names the failed rung as failed', () => {
  const note = tdrSalvageCapNote({ failedMhz: 2460, cappedMhz: 2450 });
  assert.match(note, /TDR at 2460 MHz/);
  assert.match(note, /capped at the last verified 2450 MHz/);
  assert.match(note, /not a pass/);
});
