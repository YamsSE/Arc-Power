// Fake-only unit test for the standalone Electron session provenance authority.
// No fs, env, IPC, backend or subprocess dependency: it imports the pure module
// and asserts its admission rules only.
import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyOrigin, createSessionProvenance, isProvenIdentity } from './session-provenance.js';

const ID = 'pci:0x00008086:0x000056a0@3:0.0';
const OTHER = 'pci:0x00008086:0x000056a0@4:0.0';

const draft = (overrides = {}) => ({
  identity: ID,
  origin: 'manual',
  admission: 'verified',
  exactRoute: true,
  effectiveV: -0.1,
  ...overrides,
});

test('only the exact origin tokens classify, everything else is unknown', () => {
  assert.equal(classifyOrigin('manual'), 'manual');
  assert.equal(classifyOrigin('automation'), 'automation');
  for (const hint of [undefined, null, '', 'Manual', ' manual', 'profile', 'reset', 1, {}]) {
    assert.equal(classifyOrigin(hint), 'unknown', String(hint));
  }
});

test('a forged origin hint is informational only and cannot authorize a record', () => {
  const authority = createSessionProvenance();
  // A renderer can claim anything; the authority still refuses what it cannot
  // attribute to a running automation-free route.
  const forged = draft({ origin: 'manual', admission: 'unknown' });
  assert.deepEqual(authority.publish(forged, 1), { recorded: false, reason: 'not-verified' });
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
});

test('only a verified direct manual target is recorded, per proven identity', () => {
  const authority = createSessionProvenance();
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
  assert.deepEqual(authority.publish(draft(), 1), { recorded: true, reason: null });
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.1 });
  assert.deepEqual(authority.read(OTHER), { state: 'unknown' });
});

test('an eligible verified zero is recorded as zero, never fabricated', () => {
  const authority = createSessionProvenance();
  authority.publish(draft(), 1);
  assert.deepEqual(authority.publish(draft({ effectiveV: 0 }), 2), { recorded: true, reason: null });
  assert.deepEqual(authority.read(ID), { state: 'known', value: 0 });
});

test('ineligible routes clear rather than record', () => {
  for (const bad of [
    draft({ origin: 'automation' }),
    draft({ origin: 'unknown' }),
    draft({ admission: 'failed' }),
    draft({ admission: 'unknown' }),
    draft({ exactRoute: false }),
    draft({ effectiveV: null }),
    draft({ effectiveV: Number.NaN }),
  ]) {
    const authority = createSessionProvenance();
    authority.publish(draft(), 1);
    assert.equal(authority.publish(bad, 2).recorded, false, JSON.stringify(bad));
    assert.deepEqual(authority.read(ID), { state: 'unknown' }, JSON.stringify(bad));
  }
});

test('replay and overtaken sequences are refused without rewriting the record', () => {
  const authority = createSessionProvenance();
  assert.deepEqual(authority.publish(draft(), 5), { recorded: true, reason: null });
  // A replay of the accepted sequence may not rewrite the record.
  assert.deepEqual(authority.publish(draft({ effectiveV: -0.2 }), 5), { recorded: false, reason: 'stale-sequence' });
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.1 });
  assert.deepEqual(authority.publish(draft({ effectiveV: -0.3 }), 4), { recorded: false, reason: 'stale-sequence' });
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.1 });
  // A genuinely newer sequence still wins.
  assert.deepEqual(authority.publish(draft({ effectiveV: -0.4 }), 6), { recorded: true, reason: null });
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.4 });
});

test('a stale publish never clears a newer record', () => {
  const authority = createSessionProvenance();
  assert.deepEqual(authority.publish(draft({ effectiveV: -0.15 }), 10), { recorded: true, reason: null });
  // Out-of-order delivery of an older packet must not erase the newer record.
  assert.deepEqual(authority.publish(draft({ effectiveV: -0.3 }), 9), { recorded: false, reason: 'stale-sequence' });
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.15 });
  // A newer packet still governs admission, so a newer unverified outcome
  // clears the record it overtook.
  assert.deepEqual(authority.publish(draft({ effectiveV: null }), 11), { recorded: false, reason: 'bad-value' });
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
});

test('invalidation fails closed until a strictly newer verified success', () => {
  const authority = createSessionProvenance();
  authority.publish(draft(), 1);
  authority.invalidate(ID);
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
  assert.deepEqual(authority.publish(draft(), 1), { recorded: false, reason: 'stale-sequence' });
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
  assert.deepEqual(authority.publish(draft(), 2), { recorded: true, reason: null });
});

test('unproven identities and missing sequences are refused', () => {
  for (const identity of ['', 'pci:', 'pnp:PCI\\VEN_8086', 'pci:0x00008086:0x000056a0',
    'pci:0x00008086:0x000056a0@0:0.0',
    // The zero address is rejected numerically, so padding cannot smuggle it
    // past the check (same cases as the Rust authority's suite).
    'pci:0x00008086:0x000056a0@000:00.0', 'pci:0x00008086:0x000056a0@00:0.0',
    // Field width matches the Rust validator.
    'pci:0x00008086:0x000056a0@3:0.00', 'pci:0x00008086:0x000056a0@3:000.0',
    'pci:0x00008086:0x000056a0@256:0.0',
    'pci:0x00008086:0x000056a0@3:32.0', 'token:abc', 'pci:8086:56a0@3:0.0', null]) {
    assert.equal(isProvenIdentity(identity), false, String(identity));
    const authority = createSessionProvenance();
    assert.deepEqual(authority.publish(draft({ identity }), 1), { recorded: false, reason: 'bad-identity' });
  }
  const authority = createSessionProvenance();
  for (const sequence of [0, -1, 1.5, Number.NaN, undefined, '1']) {
    assert.deepEqual(authority.publish(draft(), sequence), { recorded: false, reason: 'missing-sequence' });
  }
});

test('one identity never leaks into another and close is permanent', () => {
  const authority = createSessionProvenance();
  authority.publish(draft(), 1);
  authority.publish(draft({ identity: OTHER, effectiveV: null }), 2);
  assert.deepEqual(authority.read(ID), { state: 'known', value: -0.1 });
  assert.deepEqual(authority.read(OTHER), { state: 'unknown' });
  authority.close();
  assert.deepEqual(authority.read(ID), { state: 'unknown' });
  assert.deepEqual(authority.publish(draft(), 3), { recorded: false, reason: 'closed' });
});
