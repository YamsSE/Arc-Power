import test from 'node:test';
import assert from 'node:assert/strict';
import {
  AUTO_OC_CAPS_RETRY_DELAYS_MS, AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE,
  classifyVramFailure,
  planEscalationLadder,
  autoOcOffsetStatus, autoOcRecheckAnnouncement, autoOcRecoveryRefusal, autoOcRetestPlan,
  autoOcUsableRange, readAutoOcCapsWithRetry,
} from './auto-oc.ts';

test('VRAM fatal evidence wins over benign, inconclusive, and artifact verdicts', () => {
  for (const evidence of [
    { outcome: 'passed', tdrDelta: 1, hostClass: 'benign' },
    { outcome: 'warning', wheaDelta: 1, hostClass: 'inconclusive' },
    { outcome: 'health', artifactDelta: 1, tempC: 90, abortTemperatureC: 85 },
    { outcome: 'aborted', abortReason: 'device-removed' },
  ]) assert.equal(classifyVramFailure(evidence), 'fatal');
});

test('VRAM validation recovery only chooses preceding verified uneven rungs', () => {
  const ladder = planEscalationLadder({ primary: 50, vram: 2460, verifiedVram: [2400, 2450, 2460] });
  assert.deepEqual(ladder.map((rung) => [rung.primary, rung.vram]), [[50, 2460], [50, 2450], [50, 2400]]);
});
import { autoOcRetestAllowed, autoOcRetestCandidate } from './auto-oc-interrupted.ts';
import { autoOcLiveRunAllowed } from './auto-oc-gate.ts';
import { autoOcDialState } from './auto-oc-progress.ts';

const range = { min: -100, max: 250, step: 5 };
const vfRange = { voltageMinV: 0.4, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
const curve = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];

test('offset status: a fresh supported read with a usable range is supported', () => {
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: true, range }), 'supported');
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: true, range, crashContext: true, pendingJournal: true }), 'supported');
  assert.equal(autoOcUsableRange({ min: 0, max: 100 }), true);
  assert.equal(autoOcUsableRange({ min: 0, max: 0 }), false);
  assert.equal(autoOcUsableRange({ min: 0, max: Number.NaN }), false);
  assert.equal(autoOcUsableRange(null), false);
});

test('offset status: only a clean read may claim the GPU is unsupported', () => {
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: false, range: null }), 'unsupported');
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: false, range }), 'unsupported');
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: true, range: null }), 'unsupported');
  // Crash context or a pending journal makes "unsupported" unprovable.
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: false, range: null, crashContext: true }), 'unavailable');
  assert.equal(autoOcOffsetStatus({ readOk: true, supported: false, range: null, pendingJournal: true }), 'unavailable');
});

test('offset status: a failed read is unavailable, never unsupported', () => {
  assert.equal(autoOcOffsetStatus({ readOk: false, supported: false, range: null }), 'unavailable');
  assert.equal(autoOcOffsetStatus({ readOk: false, supported: true, range }), 'unavailable');
});

function retryHarness(results) {
  const reads = [...results];
  const sleeps = [];
  let calls = 0;
  return {
    sleeps,
    get calls() { return calls; },
    read: async () => {
      const next = reads.shift();
      calls += 1;
      if (next instanceof Error) throw next;
      return next;
    },
    sleep: async (ms) => { sleeps.push(ms); },
    aborted: () => false,
  };
}

test('bounded caps re-read: the delays are 0/250/750 and at most three attempts run', async () => {
  assert.deepEqual([...AUTO_OC_CAPS_RETRY_DELAYS_MS], [0, 250, 750]);
  const fail = new Error('driver read failed');
  const harness = retryHarness([fail, fail, fail, fail]);
  const result = await readAutoOcCapsWithRetry(harness);
  assert.deepEqual(result, { ok: false, aborted: false, attempts: 3, error: 'driver read failed' });
  assert.equal(harness.calls, 3, 'never a fourth attempt');
  assert.deepEqual(harness.sleeps, [250, 750], 'the first attempt is immediate');
});

test('bounded caps re-read: fail-fail-success returns the third value', async () => {
  const harness = retryHarness([new Error('first'), new Error('second'), { caps: 'fresh' }]);
  const result = await readAutoOcCapsWithRetry(harness);
  assert.deepEqual(result, { ok: true, value: { caps: 'fresh' }, attempts: 3 });
  assert.deepEqual(harness.sleeps, [250, 750]);
});

test('bounded caps re-read: a first success takes exactly one attempt', async () => {
  const harness = retryHarness([{ caps: 'fresh' }]);
  const result = await readAutoOcCapsWithRetry(harness);
  assert.deepEqual(result, { ok: true, value: { caps: 'fresh' }, attempts: 1 });
  assert.deepEqual(harness.sleeps, []);
  assert.equal(harness.calls, 1);
});

test('bounded caps re-read is abortable on modal close or device change', async () => {
  let aborted = false;
  let calls = 0;
  const pending = readAutoOcCapsWithRetry({
    read: async () => { calls += 1; aborted = true; return 'late'; },
    sleep: async () => {},
    aborted: () => aborted,
  });
  // The read itself flips the abort: its late value must be discarded.
  assert.deepEqual(await pending, { ok: false, aborted: true, attempts: 1, error: null });
  assert.equal(calls, 1);
  // Already aborted: no read at all.
  const never = await readAutoOcCapsWithRetry({ read: async () => { throw new Error('must not run'); }, sleep: async () => {}, aborted: () => true });
  assert.deepEqual(never, { ok: false, aborted: true, attempts: 0, error: null });
});

test('retest candidate: absent or malformed verified data yields no candidate', () => {
  const base = { mode: 'core', coreRange: range, vfRange };
  assert.equal(autoOcRetestCandidate({ ...base, verified: null }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: undefined }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: {} }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: { targetMhz: 50 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: { lastVerifiedMhz: 25 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: { targetMhz: Number.NaN, lastVerifiedMhz: 25 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: { targetMhz: 50, lastVerifiedMhz: Infinity } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, verified: { targetMhz: '50', lastVerifiedMhz: 25 } }), null);
});

test('retest candidate: values must sit inside the LIVE supported range', () => {
  const base = { mode: 'core', vfRange };
  assert.equal(autoOcRetestCandidate({ ...base, coreRange: null, verified: { targetMhz: 50, lastVerifiedMhz: 25 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, coreRange: range, verified: { targetMhz: 50, lastVerifiedMhz: 251 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, coreRange: range, verified: { targetMhz: 251, lastVerifiedMhz: 25 } }), null);
  assert.equal(autoOcRetestCandidate({ ...base, coreRange: range, verified: { targetMhz: 50, lastVerifiedMhz: -101 } }), null);
  assert.deepEqual(autoOcRetestCandidate({ ...base, coreRange: range, verified: { targetMhz: 50, lastVerifiedMhz: 25 } }),
    { coreMhz: 25, vfCurve: null });
  // A verified 0 MHz (stock) is a real value and stays a candidate.
  assert.deepEqual(autoOcRetestCandidate({ ...base, coreRange: range, verified: { targetMhz: 25, lastVerifiedMhz: 0 } }),
    { coreMhz: 0, vfCurve: null });
});

test('retest candidate: mode consistency - core never carries a curve', () => {
  const verified = { targetMhz: 50, lastVerifiedMhz: 25, verifiedCurve: curve };
  assert.equal(autoOcRetestCandidate({ mode: 'core', coreRange: range, vfRange, verified }), null);
  assert.equal(autoOcRetestCandidate({ mode: null, coreRange: range, vfRange, verified: { targetMhz: 50, lastVerifiedMhz: 25 } }), null);
});

test('retest candidate: VF requires a valid native curve, a live VF range and zero scalars', () => {
  const vf = { targetMhz: 0, lastVerifiedMhz: 0, verifiedCurve: curve };
  assert.deepEqual(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange, verified: vf }),
    { coreMhz: 0, vfCurve: curve });
  assert.equal(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange: null, verified: vf }), null);
  assert.equal(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange, verified: { ...vf, verifiedCurve: undefined } }), null);
  assert.equal(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange,
    verified: { ...vf, verifiedCurve: [{ voltageV: 1, freqMhz: 2000 }, { voltageV: 0.8, freqMhz: 1000 }] } }), null);
  assert.equal(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange,
    verified: { ...vf, verifiedCurve: [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: Number.NaN }] } }), null);
  // A VF journal keeps the scalar offsets at zero.
  assert.equal(autoOcRetestCandidate({ mode: 'vf', coreRange: range, vfRange,
    verified: { ...vf, lastVerifiedMhz: 25 } }), null);
});

function dial(extra) {
  return autoOcDialState({
    running: false, cancelled: false, preview: false, gateEnabled: true, gateReason: '',
    refusal: 'This GPU has no writable frequency offset.', message: '', status: null, ...extra,
  });
}

test('an unavailable frequency control blocks Run and the VF start until a Re-check proves it', () => {
  const admission = (offsetStatus, staleCapsSupported) => autoOcLiveRunAllowed({
    preview: false,
    refusal: autoOcRecoveryRefusal(offsetStatus, staleCapsSupported
      ? null
      : { code: 'no-frequency-offset', message: 'This GPU has no writable frequency offset.' }),
    gateEnabled: true,
    hasTarget: true,
  });
  // The bounded re-read failed: stale cached caps still look supported, but
  // neither Run nor the VF start may be admitted while the dial says unavailable.
  assert.equal(admission('unavailable', true), false, 'Run stays disabled');
  assert.equal(admission('unavailable', false), false, 'the unsupported claim is replaced, still blocked');
  // A successful Re-check proves the control again.
  assert.equal(admission('supported', true), true, 'Run re-enables after Re-check');
  // A proven unsupported read keeps the existing block.
  assert.equal(admission('unsupported', false), false);
});

test('the recovery refusal replaces only the unproven unsupported claim', () => {
  assert.deepEqual(autoOcRecoveryRefusal('unavailable', null),
    { code: 'frequency-unavailable', message: AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE });
  assert.deepEqual(autoOcRecoveryRefusal('unavailable', { code: 'no-frequency-offset', message: 'This GPU has no writable frequency offset.' }),
    { code: 'frequency-unavailable', message: AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE });
  assert.deepEqual(autoOcRecoveryRefusal('unavailable', { code: 'not-stock', message: 'Reset the GPU to stock (0 MHz) first.' }),
    { code: 'not-stock', message: 'Reset the GPU to stock (0 MHz) first.' });
  assert.equal(autoOcRecoveryRefusal('supported', null), null);
  assert.equal(autoOcRecoveryRefusal('unsupported', null), null);
});

test('Re-check announcement names only a proven recovery', () => {
  assert.equal(autoOcRecheckAnnouncement('ok', 'supported'), 'GPU control is available again.');
  assert.equal(autoOcRecheckAnnouncement('ok', 'unsupported'), 'Still unavailable.');
  assert.equal(autoOcRecheckAnnouncement('ok', 'unavailable'), 'Still unavailable.');
  assert.equal(autoOcRecheckAnnouncement('failed', 'supported'), 'Still unavailable.');
  assert.equal(autoOcRecheckAnnouncement('aborted', 'supported'), null, 'an aborted re-read has no verdict');
});

test('retest gate needs healthy caps, a verified restore, no TDR decision and no active run', () => {
  const healthy = { offsetStatus: 'supported', capsUnverified: false, restoreVerified: true, tdrDecisionPending: false, runActive: false };
  assert.equal(autoOcRetestAllowed(healthy), true);
  for (const patch of [
    { offsetStatus: 'unsupported' }, { offsetStatus: 'unavailable' }, { capsUnverified: true },
    { restoreVerified: false }, { tdrDecisionPending: true }, { runActive: true },
  ]) {
    assert.equal(autoOcRetestAllowed({ ...healthy, ...patch }), false, JSON.stringify(patch));
  }
});

test('the retest plan re-tests one core tuple and never rewrites the other stages', () => {
  const plan = autoOcRetestPlan(null, 75);
  const byStage = Object.fromEntries(plan.stages.map((stage) => [stage.stage, stage]));
  // No planned step row: the retest's only row is the emitted 60 s validation.
  assert.deepEqual(byStage.core.steps, []);
  assert.equal(byStage.core.limit, 75);
  assert.equal(byStage.core.skipReason, null);
  assert.equal(byStage.core.current, 0);
  for (const stage of ['pl', 'voltage', 'vram']) {
    assert.equal(byStage[stage].steps.length, 0, stage + ' has no steps');
    assert.equal(byStage[stage].skipReason, 'excluded');
    assert.equal(byStage[stage].current, null, stage + ' cannot seed a profile winner');
  }
  // Keeps the live plan's abort temperature/soak when one is supplied.
  const live = { stages: [], soakSeconds: 20, abortTemperatureC: 85 };
  assert.equal(autoOcRetestPlan(live, 25).abortTemperatureC, 85);
});

test('dial caption: unavailable never repeats the unsupported driver claim', () => {
  const unavailable = dial({ offsetStatus: 'unavailable' });
  assert.equal(unavailable.head, 'Unavailable');
  assert.equal(unavailable.sub, AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE);
  assert.doesNotMatch(unavailable.sub, /no writable frequency offset/);
  // A proven unsupported read keeps the existing sentence.
  const unsupported = dial({ offsetStatus: 'unsupported' });
  assert.equal(unsupported.head, 'Blocked');
  assert.equal(unsupported.sub, 'This GPU has no writable frequency offset.');
  // Supported with no refusal is the ordinary ready caption.
  const supported = dial({ offsetStatus: 'supported', refusal: null });
  assert.equal(supported.head, 'Ready');
});
