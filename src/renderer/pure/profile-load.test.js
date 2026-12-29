import test from 'node:test';
import assert from 'node:assert/strict';
import { applyProfileOnce, verifiedStockResetForProfile } from './profile-load.ts';
import { profileApplyOutcome } from './settings.ts';

const isStockState = (state) => state?.powerLimitW === 66 && state?.gpuVoltOffsetV === 0;
const caps = { fan: { canControl: false, modes: [] }, ranges: { powerLimitW: { default: 66 }, gpuVoltOffsetV: { default: 0 } } };
const tuned = { powerLimitW: 181, gpuVoltOffsetV: -0.075 };

test('a profile load proceeds only after a verified stock reset', async () => {
  let resets = 0;
  const verified = await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => { resets += 1; return { state: { powerLimitW: 66, gpuVoltOffsetV: 0 } }; },
  });
  assert.deepEqual(verified, { powerLimitW: 66, gpuVoltOffsetV: 0 });
  assert.equal(resets, 1);

  const unverified = await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => ({ state: { powerLimitW: 90 } }),
  });
  assert.equal(unverified, null, 'a reset whose read-back is not stock is not proof');

  const failed = await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => { throw new Error('the driver refused'); },
  });
  assert.equal(failed, null, 'a rejected reset is not proof');

  let calls = 0;
  assert.deepEqual(await verifiedStockResetForProfile({
    deviceId: 1, caps, state: { powerLimitW: 66, gpuVoltOffsetV: 0 }, isStock: isStockState,
    resetToDefaults: async () => { calls += 1; return null; },
  }), { powerLimitW: 66, gpuVoltOffsetV: 0 });
  assert.equal(calls, 0, 'an already-stock target never resets');
});

test('the verified reset then sends the distinct saved power and voltage to exactly one apply', async () => {
  const profile = { id: 'p', name: 'A770 tuning', deviceKey: 'gpu',
    settings: { powerLimitW: 181, gpuVoltOffsetV: -0.075 } };
  const state = { powerLimitW: 66, gpuVoltOffsetV: 0 };
  const writes = [];
  const targetDevice = { id: 1, deviceKey: 'pci:0x00008086:0x000056a0@9:0.0', name: 'Arc A770',
    pciVendorId: '0x00008086', pciDeviceId: '0x000056a0', bdf: { bus: 9, device: 0, function: 0 } };
  const attempt = await applyProfileOnce(
    { profile, deviceId: 1, caps, state, targetDevice },
    { listProfiles: async () => ({ profiles: [profile], settings: {} }), isCurrent: () => true,
      applySettings: async (deviceId, settings, opts) => {
        writes.push({ deviceId, settings, opts });
        return {
          result: { ok: true, perControl: {
            powerLimitW: { ok: true, readBackEqual: true, readBackValue: 181 },
            gpuVoltOffsetV: { ok: true, readBackEqual: true, readBackValue: -0.075 },
          } },
          state: { powerLimitW: 181, gpuVoltOffsetV: -0.075 },
        };
      } },
  );
  assert.equal(attempt.kind, 'applied');
  assert.equal(writes.length, 1, 'exactly one apply');
  assert.equal(writes[0].deviceId, 1);
  assert.deepEqual(writes[0].settings, { powerLimitW: 181, gpuVoltOffsetV: -0.075 },
    'distinct saved power and voltage reach the apply unchanged');
  assert.equal(writes[0].opts.profileApply, true);
  assert.equal(writes[0].opts.expectedTarget.deviceKey, 'pci:0x00008086:0x000056a0@9:0.0');
  assert.equal(writes[0].opts.expectedTarget.physicalTarget.pciDeviceId, '0x000056a0');
  assert.equal(attempt.response.state.powerLimitW, 181);
  assert.equal(attempt.response.result.perControl.gpuVoltOffsetV.readBackValue, -0.075);

  const outcome = profileApplyOutcome(attempt.response.result, profile.name, 2);
  assert.equal(outcome.markActive, true);
  assert.equal(outcome.tone, 'success');
});

test('a failed profile apply or a stale profile row never becomes a false success', async () => {
  const profile = { id: 'p', name: 'A770 tuning', deviceKey: 'gpu',
    settings: { powerLimitW: 181, gpuVoltOffsetV: -0.075 } };
  let applied = 0;
  const failure = await applyProfileOnce(
    { profile, deviceId: 1, caps, state: { powerLimitW: 66 }, targetDevice: { id: 1, deviceKey: 'gpu' } },
    { listProfiles: async () => ({ profiles: [profile], settings: {} }), isCurrent: () => true,
      applySettings: async () => {
        applied += 1;
        return { result: { ok: false, perControl: {
          gpuVoltOffsetV: { ok: false, readBackEqual: false, stateMayHaveChanged: true,
            message: 'The voltage offset may have changed but its read-back was not verified.' },
        } }, state: { powerLimitW: 181 } };
      } },
  );
  assert.equal(applied, 1);
  assert.equal(failure.kind, 'applied');
  const outcome = profileApplyOutcome(failure.response.result, profile.name, 1);
  assert.equal(outcome.markActive, false, 'a refused apply never marks the profile active');

  let listed = 0;
  const stale = await applyProfileOnce(
    { profile, deviceId: 1, caps, state: { powerLimitW: 66 }, targetDevice: { id: 1, deviceKey: 'gpu' } },
    { listProfiles: async () => { listed += 1; return { profiles: [{ ...profile, settings: { powerLimitW: 150 } }], settings: {} }; },
      isCurrent: (p, profiles) => profiles.some((candidate) => JSON.stringify(candidate) === JSON.stringify(p)),
      applySettings: async () => { throw new Error('must not apply a stale profile'); } },
  );
  assert.equal(listed, 1);
  assert.deepEqual(stale, { kind: 'stale' });
});

test('a failed verified reset reports its evidence without changing the result', async () => {
  const rejected = [];
  assert.equal(await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => { throw new Error('the driver refused'); },
    onFailure: (evidence) => rejected.push(evidence),
  }), null);
  assert.equal(rejected.length, 1);
  assert.equal(rejected[0].error.message, 'the driver refused');
  assert.equal(rejected[0].afterState, null);

  const unverified = [];
  assert.equal(await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => ({ state: { powerLimitW: 90 } }),
    onFailure: (evidence) => unverified.push(evidence),
  }), null);
  assert.deepEqual(unverified, [{ error: null, afterState: { powerLimitW: 90 } }]);

  const succeeded = [];
  assert.deepEqual(await verifiedStockResetForProfile({
    deviceId: 1, caps, state: tuned, isStock: isStockState,
    resetToDefaults: async () => ({ state: { powerLimitW: 66, gpuVoltOffsetV: 0 } }),
    onFailure: (evidence) => succeeded.push(evidence),
  }), { powerLimitW: 66, gpuVoltOffsetV: 0 });
  assert.equal(succeeded.length, 0, 'a verified reset never reports failure evidence');
});
