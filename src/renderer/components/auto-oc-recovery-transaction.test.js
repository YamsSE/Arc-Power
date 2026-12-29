import test from 'node:test';
import assert from 'node:assert/strict';
import {
  RECOVERY_SETTLE_DELAYS_MS,
  RECOVERY_STILL_RUNNING_MESSAGE,
  RECOVERY_UNAVAILABLE_MESSAGE,
  recoveryReplyOutcome,
  recoveryReplyUiState,
  recoveryTransactionAvailable,
  recoveryTransactionRequest,
  stockRecoveryRequest,
} from '../pure/auto-oc-recovery-transaction.ts';
import { createDeferredResultOperations } from '../auto-oc-result-operations.ts';

const target = {
  deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
  physicalTarget: {
    deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
    pciVendorId: '0x00008086',
    pciDeviceId: '0x0000e20b',
    bdf: { bus: 3, device: 0, function: 0 },
  },
};

function provenReply(overrides = {}) {
  return {
    status: 'stock-proven',
    message: 'The GPU was restored to stock.',
    state: null,
    readBackProven: true,
    journal: 'cleared',
    activeProfile: 'none',
    steps: {},
    ...overrides,
  };
}

function fakeApi(reply, calls) {
  return {
    recoveryTransaction: async (deviceId, request) => {
      calls.push({ deviceId, request });
      return reply;
    },
    getCurrentSettings: async () => ({}),
    getCapabilities: async () => ({}),
    ocModeSet: async () => ({ ocMode: 'advanced' }),
    profilesList: async () => ({ profiles: [], settings: {} }),
    profilesSave: async () => ({ profiles: [] }),
    profilesActivateSnapshot: async () => ({ status: 'success', committed: true }),
    autoOcJournalClear: async () => null,
  };
}

function operations(api) {
  return createDeferredResultOperations({
    api,
    currentBinding: () => null,
    selection: () => ({ deviceId: 1, expectedTarget: target }),
    applyPatch: async () => ({}),
    applyWithDeadline: async () => ({}),
    cleanupPending: () => false,
    recordCleanup: () => {},
    baselineMeanMhz: () => null,
  });
}

test('the transaction is offered only when the bridge method exists on a real host', () => {
  assert.equal(recoveryTransactionAvailable({}, false), false);
  assert.equal(recoveryTransactionAvailable(null, false), false);
  assert.equal(recoveryTransactionAvailable({ recoveryTransaction: () => {} }, true), false,
    'a mock/preview host refuses every recovery write');
  assert.equal(recoveryTransactionAvailable({ recoveryTransaction: () => {} }, false), true);
  assert.equal(RECOVERY_UNAVAILABLE_MESSAGE,
    'Reset is unavailable because exclusive access cannot be verified. No recovery writes will be made; seek support.');
});

test('the request carries the renderer read as a hint and needs a physical target', () => {
  assert.equal(recoveryTransactionRequest({ kind: 'reset', expectedTarget: null, activeProfileId: null }), null);
  assert.deepEqual(
    recoveryTransactionRequest({ kind: 'reset', expectedTarget: target, activeProfileId: null }),
    { kind: 'reset', expectedTarget: target, expectedActiveProfileId: null },
  );
  const merged = recoveryTransactionRequest({ kind: 'both', expectedTarget: target, activeProfileId: 'p1' });
  assert.equal(merged.kind, 'deactivate-reset');
  assert.equal(merged.expectedActiveProfileId, 'p1');
});

test('a plain reset success names the proven stock end state', () => {
  const outcome = recoveryReplyOutcome(provenReply());
  assert.equal(outcome.success, true);
  assert.equal(outcome.message, 'Settings reset to defaults.');
  assert.equal(outcome.keepJournal, false);
});

test('a merged success names both proven outcomes', () => {
  const outcome = recoveryReplyOutcome(provenReply({
    status: 'stock-proven-profile-cleared', activeProfile: 'cleared',
  }));
  assert.equal(outcome.success, true);
  assert.equal(outcome.message, 'Profile deactivated and settings reset.');
});

test('no non-success status ever claims success and the journal stays visible', () => {
  for (const status of ['refused', 'failed', 'timeout', 'journal-changed', 'profile-changed']) {
    const outcome = recoveryReplyOutcome({
      status,
      message: 'host says ' + status,
      readBackProven: status !== 'timeout',
      journal: 'kept',
      activeProfile: 'kept',
      steps: {},
    });
    assert.equal(outcome.success, false, status);
    assert.equal(outcome.keepJournal, true, status);
    assert.notEqual(outcome.message, 'Settings reset to defaults.', status);
    assert.notEqual(outcome.message, 'Profile deactivated and settings reset.', status);
    assert.equal(outcome.message, 'host says ' + status);
  }
});

test('a proven status without the read-back or a settled journal is not a success', () => {
  assert.equal(recoveryReplyOutcome(provenReply({ readBackProven: false })).success, false);
  assert.equal(recoveryReplyOutcome(provenReply({ journal: 'kept' })).success, false);
  assert.equal(recoveryReplyOutcome(null).success, false);
});

test('a proven reply whose own read-back still carries a core offset is not a success', () => {
  const residual = recoveryReplyOutcome(provenReply({ state: { gpuFreqOffsetMhz: 175 } }));
  assert.equal(residual.success, false);
  assert.equal(residual.tone, 'error');
  assert.match(residual.message, /core frequency offset is still 175 MHz/);
  assert.equal(recoveryReplyUiState(residual).canRetry, true,
    'the reset stays available for a retry');
  // Zero, absent or unjudgeable offsets keep the proven verdict.
  assert.equal(recoveryReplyOutcome(provenReply({ state: { gpuFreqOffsetMhz: 0 } })).success, true);
  assert.equal(recoveryReplyOutcome(provenReply({ state: {} })).success, true);
  assert.equal(recoveryReplyOutcome(provenReply({ state: null })).success, true);
});

test('a timeout keeps the busy state, forbids a retry and re-reads with bounded backoff', () => {
  const outcome = recoveryReplyOutcome({
    status: 'timeout',
    message: 'The recovery did not finish within 20 s; it continues in the background.',
    readBackProven: false,
    journal: 'kept',
    activeProfile: 'kept',
    steps: {},
  });
  const ui = recoveryReplyUiState(outcome);
  assert.equal(ui.busy, true);
  assert.equal(ui.notice, RECOVERY_STILL_RUNNING_MESSAGE);
  assert.equal(ui.canRetry, false);
  assert.deepEqual([...RECOVERY_SETTLE_DELAYS_MS], [500, 1000, 2000, 4000]);
  assert.ok(RECOVERY_SETTLE_DELAYS_MS.reduce((total, delay) => total + delay, 0) <= 8000,
    'the backoff is bounded');
  assert.equal(recoveryReplyUiState(recoveryReplyOutcome(provenReply())).busy, false);
});

test('stockRecoveryRequest needs an exact pending record and a physical target', () => {
  assert.equal(stockRecoveryRequest({ expectedTarget: target, journal: null }), null);
  assert.equal(stockRecoveryRequest({ expectedTarget: target, journal: { phase: 'completed' } }), null);
  assert.equal(stockRecoveryRequest({ expectedTarget: null, journal: { phase: 'applying' } }), null);
  const request = stockRecoveryRequest({ expectedTarget: target, journal: { phase: 'applying' } });
  assert.equal(request.kind, 'reset');
  assert.equal(request.expectedActiveProfileId, null);
});

test('recoverStock uses the transaction only for an exact stock reset', async () => {
  const calls = [];
  const api = fakeApi(provenReply({ journal: 'none' }), calls);
  const ops = operations(api);
  let result = await ops.recoverStock({ deviceId: 1, deviceKey: target.deviceKey, expectedTarget: target, journal: null });
  assert.equal(calls.length, 0, 'no exact record, no transaction');
  assert.equal(result.ok, false);
  result = await ops.recoverStock({ deviceId: 1, deviceKey: target.deviceKey, expectedTarget: target, journal: { phase: 'completed' } });
  assert.equal(calls.length, 0, 'a completed record is not a recovery target');
  assert.equal(result.ok, false);
  result = await ops.recoverStock({ deviceId: 1, deviceKey: target.deviceKey, expectedTarget: target, journal: { phase: 'applying', runId: 'r1' } });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].deviceId, 1);
  assert.equal(calls[0].request.kind, 'reset');
  assert.equal(calls[0].request.expectedActiveProfileId, null);
  assert.equal(result.ok, true);
  assert.equal(result.message, 'Settings reset to defaults.');
});

test('recoverStock without the bridge method keeps the fail-closed message', async () => {
  const calls = [];
  const api = fakeApi(provenReply(), calls);
  delete api.recoveryTransaction;
  const result = await operations(api).recoverStock({
    deviceId: 1, deviceKey: target.deviceKey, expectedTarget: target,
    journal: { phase: 'applying' },
  });
  assert.equal(result.ok, false);
  assert.equal(calls.length, 0);
  assert.match(result.message, /exclusive access cannot be verified/);
});

test('recoverStock carries a host refusal instead of claiming a restore', async () => {
  const calls = [];
  const api = fakeApi({
    status: 'profile-changed',
    code: 'profile-changed',
    message: 'An active profile was found; use Deactivate & Revert.',
    readBackProven: true,
    journal: 'kept',
    activeProfile: 'kept',
    steps: {},
  }, calls);
  const result = await operations(api).recoverStock({
    deviceId: 1, deviceKey: target.deviceKey, expectedTarget: target,
    journal: { phase: 'applying' },
  });
  assert.equal(calls.length, 1);
  assert.equal(result.ok, false);
  assert.equal(result.message, 'An active profile was found; use Deactivate & Revert.');
});

test('recoverPendingResult stays blocked: the transaction restores stock, not the pre-sweep tuple', async () => {
  const api = fakeApi(provenReply(), []);
  const result = await operations(api).recoverPendingResult({});
  assert.equal(result.kind, 'blocked');
  assert.match(result.message, /exclusive access cannot be verified/);
});
