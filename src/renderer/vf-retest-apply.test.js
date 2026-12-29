import test from 'node:test';
import assert from 'node:assert/strict';
import { applyVerifiedCurveWrite, verifiedCurveReadBack } from './vf-retest-apply.ts';
import { isVfCleanupLatched } from './pure/vf-apply-outcome.ts';

const requested = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
const live = [{ voltageV: 0.7, freqMhz: 900 }, { voltageV: 0.9, freqMhz: 1900 }];
const range = { voltageMinV: 0.4, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };

function rig(envelope, deviceKey = 'retest-gpu') {
  const journals = [];
  const writes = [];
  return {
    journals,
    writes,
    run: () => applyVerifiedCurveWrite({
      requested, live, range, deviceKey,
      write: async (curve, previous) => {
        writes.push({ curve, previous });
        return envelope;
      },
      journal: async (phase, verifiedCurve) => { journals.push({ phase, verifiedCurve }); },
    }),
  };
}

test('a successful adopted readback is the only thing journaled as verified', async () => {
  const adopted = [{ voltageV: 0.8, freqMhz: 1020 }, { voltageV: 1, freqMhz: 2020 }];
  const r = rig({ ok: true, readBackCurve: adopted, driverAdjusted: true });
  const result = await r.run();
  assert.deepEqual(result, { ok: true, applied: adopted });
  assert.deepEqual(r.writes, [{ curve: requested, previous: live }]);
  assert.equal(r.journals.length, 2);
  // Before the write the record may only claim the LIVE curve as verified.
  assert.equal(r.journals[0].phase, 'applying');
  assert.deepEqual(r.journals[0].verifiedCurve, live);
  assert.notDeepEqual(r.journals[0].verifiedCurve, requested, 'the request is never pre-verified');
  // After the write the READ-BACK is the verified curve, never the request.
  assert.equal(r.journals[1].phase, 'soaking');
  assert.deepEqual(r.journals[1].verifiedCurve, adopted);
  assert.equal(isVfCleanupLatched('retest-gpu'), false);
});

test('a shape-equal no-op readback (shifted voltage origin) is accepted', async () => {
  const shiftedOrigin = [{ voltageV: 0.75, freqMhz: 1000 }, { voltageV: 0.95, freqMhz: 2000 }];
  const result = await rig({ ok: true, silentNoop: true, readBackCurve: shiftedOrigin }).run();
  assert.deepEqual(result, { ok: true, applied: shiftedOrigin });
});

test('a silent no-op that kept a different live curve is unverified, not applied', async () => {
  const r = rig({ ok: true, silentNoop: true, readBackCurve: live });
  const result = await r.run();
  assert.equal(result.ok, false);
  assert.equal(result.kind, 'unverified');
  assert.equal(r.journals.length, 1, 'nothing is journaled as verified');
  assert.equal(r.journals[0].phase, 'applying');
});

test('a normalized-away readback outside the adoption allowance is unverified', async () => {
  const farBelow = [{ voltageV: 0.8, freqMhz: 700 }, { voltageV: 1, freqMhz: 1400 }];
  const result = await rig({ ok: true, readBackCurve: farBelow }).run();
  assert.equal(result.ok, false);
  assert.equal(result.kind, 'unverified');
  // Per-point adoption is bounded: one point within, another far outside fails.
  assert.equal(verifiedCurveReadBack(requested,
    [{ voltageV: 0.8, freqMhz: 1020 }, { voltageV: 1, freqMhz: 1400 }], range), false);
  // A read-back of another length is never this write.
  assert.equal(verifiedCurveReadBack(requested, [requested[0]], range), false);
});

test('a cleanup-pending envelope is a protection stop that latches the device', async () => {
  const key = 'retest-cleanup-gpu';
  const r = rig({ ok: true, cleanupPending: true, readBackCurve: requested }, key);
  const result = await r.run();
  assert.equal(result.ok, false);
  assert.equal(result.kind, 'cleanup-pending');
  assert.match(result.message, /not a driver refusal/);
  assert.equal(isVfCleanupLatched(key), true, 'the shared latch recorded the stop');
  assert.equal(r.journals.length, 1, 'no verified journal after a protection stop');
  // The diagnostic form is the same stop.
  const diagnostic = await rig({ ok: true, vfDiagnostic: { code: 'VF_CLEANUP_PENDING' }, readBackCurve: requested }, 'retest-cleanup-2').run();
  assert.equal(diagnostic.kind, 'cleanup-pending');
});

test('a genuine native refusal is reported with the host message', async () => {
  const result = await rig({ ok: false, message: 'driver refused: upward re-solve' }).run();
  assert.deepEqual(result, { ok: false, kind: 'refused', message: 'driver refused: upward re-solve' });
});
