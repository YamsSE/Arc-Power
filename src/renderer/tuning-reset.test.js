import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  RECOVERY_STILL_RUNNING_MESSAGE,
  RECOVERY_UNAVAILABLE_MESSAGE,
} from './pure/auto-oc-recovery-transaction.ts';
import {
  TUNING_RESET_BUSY_REASON,
  TUNING_RESET_MOCK_REASON,
  resetReadStillTargets,
  runTuningReset,
  tuningResetAvailability,
} from './tuning-reset.ts';

const device = {
  id: 1,
  name: 'Intel Arc B580',
  deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
  pciVendorId: '0x00008086',
  pciDeviceId: '0x0000e20b',
  bdf: { bus: 3, device: 0, function: 0 },
};
const target = {
  deviceKey: device.deviceKey,
  physicalTarget: {
    deviceKey: device.deviceKey,
    pciVendorId: device.pciVendorId,
    pciDeviceId: device.pciDeviceId,
    bdf: { bus: 3, device: 0, function: 0 },
  },
};
const caps = {
  deviceKey: device.deviceKey,
  controls: { gpuFreqOffset: true, gpuVoltOffset: true, powerLimit: true, vramFreqOffset: true },
  ranges: { powerLimitW: { default: 190 }, vramFreqOffsetGts: { default: 0 } },
};
const stockState = {
  gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 190,
  vramFreqOffsetGts: 0, gpuLock: null,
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

function timeoutReply() {
  return {
    status: 'timeout', message: 'The recovery did not finish within 20 s; it continues in the background.',
    state: null, readBackProven: false, journal: 'kept', activeProfile: 'kept', steps: {},
  };
}

function fixture(overrides = {}) {
  const calls = { transactions: [], profilesList: 0, journal: 0, refresh: 0, claims: 0, releases: 0 };
  const events = [];
  const api = {
    profilesList: async () => {
      calls.profilesList += 1;
      return overrides.profiles ?? { settings: {}, profiles: [] };
    },
    autoOcJournalGet: async () => {
      calls.journal += 1;
      return Object.hasOwn(overrides, 'journal') ? overrides.journal : null;
    },
    recoveryTransaction: async (deviceId, request) => {
      calls.transactions.push({ deviceId, request });
      if (overrides.replyError) throw overrides.replyError;
      return overrides.reply ?? provenReply();
    },
  };
  if (overrides.noTransaction) delete api.recoveryTransaction;
  const deps = {
    api,
    deviceId: device.id,
    deviceKey: device.deviceKey,
    resolveDevice: () => (Object.hasOwn(overrides, 'device') ? overrides.device : device),
    mockOrPreview: overrides.mockOrPreview ?? false,
    confirm: async () => {
      events.push('confirm');
      return overrides.confirmed ?? true;
    },
    isWriteBusy: () => overrides.writeBusy ?? false,
    claimWrite: () => {
      calls.claims += 1;
      return () => { calls.releases += 1; };
    },
    onBusy: (busy) => events.push(busy ? 'busy' : 'idle'),
    announce: (tone, title, message) => events.push({ tone, title, message }),
    refresh: async () => {
      calls.refresh += 1;
      return Object.hasOwn(overrides, 'refreshResult') ? overrides.refreshResult : { state: stockState, caps };
    },
    onProvenStock: () => events.push('proven'),
    sleep: async () => {},
    settleDelays: [0, 0],
    ...overrides.deps,
  };
  return { deps, calls, events };
}

const dismissToasts = (events) => events.filter((event) => typeof event === 'object');

test('a post-reset read is trusted only for the exact claimed adapter', () => {
  const claim = {
    focusedDeviceId: 1,
    focusedDeviceKey: device.deviceKey,
    expectedDeviceId: 1,
    expectedDeviceKey: device.deviceKey,
  };
  assert.equal(resetReadStillTargets(claim), true);
  assert.equal(resetReadStillTargets({ ...claim, focusedDeviceKey: 'pci:other' }), false,
    'a reused session id with another physical key is not the target');
  assert.equal(resetReadStillTargets({ ...claim, focusedDeviceId: 2 }), false);
  assert.equal(resetReadStillTargets({ ...claim, expectedDeviceKey: '' }), false,
    'a keyless claim can never be proven');
});

test('a post-reset read for another physical key neither publishes nor clears the latch', async () => {
  const store = {
    deviceId: 1,
    devices: [{ ...device, deviceKey: 'pci:reused-id-other-adapter' }],
    caps: { ...caps, deviceKey: 'pci:reused-id-other-adapter' },
  };
  const published = [];
  const proven = [];
  const refreshFor = (expectedKey) => async (id) => {
    const focusedKey = store.devices.find((row) => row.id === store.deviceId)?.deviceKey
      ?? store.caps?.deviceKey ?? '';
    if (!resetReadStillTargets({
      focusedDeviceId: store.deviceId,
      focusedDeviceKey: focusedKey,
      expectedDeviceId: id,
      expectedDeviceKey: expectedKey,
    })) return null;
    published.push(id);
    return { state: stockState, caps };
  };
  let setup = fixture({
    deps: { refresh: refreshFor(device.deviceKey), onProvenStock: () => proven.push('proven') },
  });
  let result = await runTuningReset(setup.deps);
  assert.equal(result.kind, 'success', 'the host proof still stands');
  assert.deepEqual(published, [], 'another adapter read is never published');
  assert.deepEqual(proven, [], 'the VF latch is never cleared from another adapter read');

  store.devices[0].deviceKey = device.deviceKey;
  setup = fixture({
    deps: { refresh: refreshFor(device.deviceKey), onProvenStock: () => proven.push('proven') },
  });
  result = await runTuningReset(setup.deps);
  assert.equal(result.kind, 'success');
  assert.deepEqual(published, [1]);
  assert.deepEqual(proven, ['proven']);
});
const hasSuccess = (events) => dismissToasts(events).some((event) => event.tone === 'success');

test('the action is offered only on a real host with the transaction, a physical target and no other write', () => {
  const base = {
    bridge: { recoveryTransaction: () => {} },
    mockOrPreview: false,
    expectedTarget: target,
    writeBusy: false,
  };
  assert.deepEqual(tuningResetAvailability(base), { available: true, reason: null });
  assert.equal(tuningResetAvailability({ ...base, bridge: {} }).reason, RECOVERY_UNAVAILABLE_MESSAGE);
  assert.equal(tuningResetAvailability({ ...base, mockOrPreview: true }).reason, TUNING_RESET_MOCK_REASON);
  assert.equal(tuningResetAvailability({ ...base, expectedTarget: null }).reason,
    'This GPU could not be identified for a recovery write.');
  assert.equal(tuningResetAvailability({ ...base, writeBusy: true }).reason, TUNING_RESET_BUSY_REASON);
});

test('the reset requires confirmation and a cancel writes nothing', async () => {
  const { deps, calls, events } = fixture({ confirmed: false });
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'cancelled');
  assert.deepEqual(events, ['confirm']);
  assert.equal(calls.transactions.length, 0);
  assert.equal(calls.claims, 0);
});

test('the request is a plain reset without an active mapping and a merged deactivate-reset with one', async () => {
  let setup = fixture();
  await runTuningReset(setup.deps);
  assert.equal(setup.calls.transactions.length, 1);
  assert.equal(setup.calls.transactions[0].deviceId, device.id);
  assert.equal(setup.calls.transactions[0].request.kind, 'reset');
  assert.equal(setup.calls.transactions[0].request.expectedActiveProfileId, null);
  assert.deepEqual(setup.calls.transactions[0].request.expectedTarget, target);

  const profile = { id: 'p1', name: 'Daily', deviceKey: device.deviceKey, settings: {}, ocOnBoot: false };
  setup = fixture({
    profiles: {
      settings: { activeProfileIds: { [device.deviceKey]: 'p1' }, activeProfileId: 'p1' },
      profiles: [profile],
    },
  });
  await runTuningReset(setup.deps);
  assert.equal(setup.calls.transactions.length, 1);
  assert.equal(setup.calls.transactions[0].request.kind, 'deactivate-reset');
  assert.equal(setup.calls.transactions[0].request.expectedActiveProfileId, 'p1');
});

test('an unavailable action never writes or claims the write slot', async () => {
  const cases = [
    ['old bridge', { noTransaction: true }, RECOVERY_UNAVAILABLE_MESSAGE],
    ['mock host', { mockOrPreview: true }, TUNING_RESET_MOCK_REASON],
    ['no identity', { device: { ...device, deviceKey: '', bdf: undefined } }, 'This GPU could not be identified for a recovery write.'],
    ['write busy', { writeBusy: true }, TUNING_RESET_BUSY_REASON],
  ];
  for (const [label, overrides, expectedReason] of cases) {
    const { deps, calls, events } = fixture(overrides);
    const result = await runTuningReset(deps);
    assert.notEqual(result.kind, 'success', label);
    assert.equal(result.message, expectedReason, label);
    assert.equal(calls.transactions.length, 0, label);
    assert.equal(calls.claims, 0, label);
    assert.equal(hasSuccess(events), false, label);
  }
});

test('a host-proven reset announces the proof, refreshes and runs the proven-stock hook', async () => {
  const { deps, calls, events } = fixture();
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'success');
  assert.match(result.message, /Settings reset to defaults/);
  assert.match(result.message, /verified the stock read-back/);
  assert.equal(calls.refresh, 1);
  assert.ok(events.includes('proven'));
  const success = dismissToasts(events).find((event) => event.tone === 'success');
  assert.ok(success);
  assert.match(success.message, /verified the stock read-back/);
});

test('a merged success names both the profile and the settings proof', async () => {
  const profile = { id: 'p1', name: 'Daily', deviceKey: device.deviceKey, settings: {}, ocOnBoot: false };
  const { deps } = fixture({
    reply: provenReply({ status: 'stock-proven-profile-cleared', activeProfile: 'cleared' }),
    profiles: {
      settings: { activeProfileIds: { [device.deviceKey]: 'p1' }, activeProfileId: 'p1' },
      profiles: [profile],
    },
  });
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'success');
  assert.match(result.message, /Profile deactivated and settings reset/);
  assert.match(result.message, /verified the stock read-back/);
});

test('a refusal, failure or conflict never claims success, keeps the journal visible and does not retry', async () => {
  for (const [status, expectedKind] of [['refused', 'refused'], ['failed', 'failed'], ['journal-changed', 'failed'], ['profile-changed', 'failed']]) {
    const reply = {
      status, message: 'host says ' + status, state: null,
      readBackProven: false, journal: 'kept', activeProfile: 'kept', steps: {},
    };
    const { deps, calls, events } = fixture({ reply });
    const result = await runTuningReset(deps);
    assert.equal(result.kind, expectedKind, status);
    assert.match(result.message, new RegExp('host says ' + status), status);
    assert.match(result.message, /journal was not cleared/, status);
    assert.equal(calls.transactions.length, 1, status);
    assert.equal(hasSuccess(events), false, status);
  }
});

test('a timeout keeps its notice, re-reads the journal without re-issuing the write, and releases busy', async () => {
  const { deps, calls, events } = fixture({ reply: timeoutReply(), journal: {} });
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'timeout');
  assert.equal(result.settled, false);
  assert.equal(calls.transactions.length, 1);
  assert.ok(calls.journal >= 2);
  assert.equal(hasSuccess(events), false);
  assert.ok(dismissToasts(events).some((event) => event.title === RECOVERY_STILL_RUNNING_MESSAGE));
  assert.deepEqual(events.filter((event) => event === 'busy' || event === 'idle'), ['busy', 'idle']);
  assert.equal(calls.releases, 1);
});

test('a settled journal after a timeout refreshes but still never re-issues the reset', async () => {
  const { deps, calls, events } = fixture({ reply: timeoutReply(), journal: null });
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'timeout');
  assert.equal(result.settled, true);
  assert.equal(calls.transactions.length, 1);
  assert.equal(calls.refresh, 1);
  assert.ok(dismissToasts(events).some((event) => event.title === 'Recovery settled'));
});

test('a thrown transaction is an honest failure with no success claim', async () => {
  const { deps, events } = fixture({ replyError: new Error('pipe closed') });
  const result = await runTuningReset(deps);
  assert.equal(result.kind, 'failed');
  assert.match(result.message, /pipe closed/);
  assert.equal(hasSuccess(events), false);
});

test('the reset module never clears the journal or the VF latch itself', () => {
  const moduleSource = readFileSync(new URL('./tuning-reset.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(moduleSource, /autoOcJournalClear|recordVfVerifiedStockRecovery|recordVfCleanupFromEnvelope/);
  assert.match(moduleSource, /recoveryTransaction\(/);
  assert.doesNotMatch(moduleSource, /resetToDefaults/);
});

function sourceRegion(source, startMarker, endMarker) {
  const start = source.indexOf(startMarker);
  assert.ok(start >= 0, 'missing start marker: ' + startMarker);
  const end = source.indexOf(endMarker, start + startMarker.length);
  assert.ok(end > start, 'missing end marker: ' + endMarker);
  return source.slice(start, end);
}

test('the Tuning page renders the action in its toolbar and confirms before the host write', () => {
  const tuning = readFileSync(new URL('./pages/tuning.ts', import.meta.url), 'utf8');
  const block = sourceRegion(tuning,
    '// --- General Reset to Defaults',
    '// --- end General Reset to Defaults ---');
  // Visible, native, shared button chrome - no bespoke widget.
  assert.match(block, /text: TUNING_RESET_LABEL/);
  assert.match(block, /class: 'btn btn-ghost btn-sm tuning-reset-defaults'/);
  assert.match(block, /type: 'button'/);
  assert.match(block, /setAttribute\('aria-busy', busy \? 'true' : 'false'\)/);
  // The confirmation explains all three consequences.
  assert.match(block, /showConfirmModal\(\{/);
  assert.match(block, /TUNING_RESET_CONFIRM_BODY/);
  assert.match(block, /confirmClass: 'btn btn-danger'/);
  // One write path: the page's existing slot, then the host transaction.
  assert.match(block, /claimTuningWrite\('reset'/);
  assert.match(block, /runTuningReset\(\{/);
  // No unguarded renderer-side reset and no journal clear.
  assert.doesNotMatch(block, /api\.resetToDefaults\s*\(/);
  assert.doesNotMatch(block, /autoOcJournalClear/);
  // The VF latch is cleared only behind the positive stock proof.
  const proof = block.indexOf('resetStockIsProven(');
  const clear = block.indexOf('recordVfVerifiedStockRecovery(');
  assert.ok(proof >= 0, 'missing the stock proof gate');
  assert.ok(clear > proof, 'the latch clear must come after the proof gate');
  // Review fix A: the post-reply read is bound to the CLAIMED physical key
  // (not just the reusable session id) before it can publish or clear.
  assert.match(block, /resetReadStillTargets\(\{/);
  assert.match(block, /focusedDeviceKey: focusedDeviceKey\(live\)/);
  assert.match(block, /claimedDeviceKey = key/);
  // Review fix B: the toolbar profile tag is re-read after a successful
  // host reset (the mapping can change without a visibility event or save).
  assert.match(tuning, /refreshProfileTag = refreshLabel;/);
  assert.match(block, /if \(result\.kind === 'success'\) void refreshProfileTag\?\.\(\)/);
  // The action is placed in the toolbar row.
  const modeRow = sourceRegion(tuning, 'const modeRow = el(', 'const metric =');
  assert.match(modeRow, /generalResetCol/);
});
