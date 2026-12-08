import test from 'node:test';
import assert from 'node:assert/strict';
import { createAlchemistVoltageEvidence } from './alchemist-voltage-evidence.ts';

const gpu = (bus = 3) => ({ id: bus, deviceKey: `pci:0x00008086:0x000056a0@${bus}:0.0`, pciVendorId: '0x00008086', pciDeviceId: '0x000056a0', bdf: { bus, device: 0, function: 0 } });
const success = { perControl: { gpuVoltOffsetV: { ok: true } } };

test('raw observations and drafts never create historical voltage evidence', () => {
  const m = createAlchemistVoltageEvidence();
  const a = gpu();
  assert.deepEqual(m.read([a], a.id), { draft: null, history: null, status: 'unknown' });
  m.setDraft([a], a.id, -0.1);
  assert.deepEqual(m.read([a], a.id), { draft: -0.1, history: null, status: 'unknown' });
  // A core-only apply/readback has no voltage request and cannot create evidence.
  assert.equal(m.begin([a], a.id, { gpuFreqOffsetMhz: 25 }), null);
  assert.equal(m.read([a], a.id).history, null);
});

test('only an unchanged explicit successful request records history; draft revisions and zero stay explicit', () => {
  const m = createAlchemistVoltageEvidence(); const a = gpu();
  m.setDraft([a], a.id, -0.1);
  const t = m.begin([a], a.id, { gpuVoltOffsetV: -0.1 });
  m.setDraft([a], a.id, -0.2);
  m.finish(t, [a], success, true);
  assert.deepEqual(m.read([a], a.id), { draft: -0.2, history: -0.1, status: 'historical-success' });
  const zero = m.begin([a], a.id, { gpuVoltOffsetV: 0 });
  m.finish(zero, [a], success, true);
  assert.equal(m.read([a], a.id).history, 0);
});

test('failures, partial, missing verdicts, clamping and lock substitution cannot create success', () => {
  const a = gpu();
  for (const [result, unchanged, settings, status] of [
    [{ perControl: { gpuVoltOffsetV: { ok: false } } }, true, { gpuVoltOffsetV: -0.1 }, 'failure'],
    [{ perControl: { gpuVoltOffsetV: { ok: false, stateMayHaveChanged: true } } }, true, { gpuVoltOffsetV: -0.1 }, 'uncertain'],
    [{ perControl: {} }, true, { gpuVoltOffsetV: -0.1 }, 'uncertain'],
    [success, false, { gpuVoltOffsetV: -0.1 }, 'uncertain'],
    [success, true, { gpuVoltOffsetV: -0.1, gpuLock: { voltageV: 1, freqMhz: 2000 } }, 'uncertain'],
  ]) {
    const m = createAlchemistVoltageEvidence();
    const token = m.begin([a], a.id, settings);
    m.finish(token, [a], result, unchanged);
    assert.equal(m.read([a], a.id).history, null);
    assert.equal(m.read([a], a.id).status, status);
  }
});

test('rejects ambiguous identities, changed targets, concurrent operations and stale completions', () => {
  const m = createAlchemistVoltageEvidence(); const a = gpu(); const b = gpu(4);
  const t = m.begin([a, b], a.id, { gpuVoltOffsetV: -0.1 });
  assert.equal(m.begin([a, b], a.id, { gpuVoltOffsetV: 0 }), null);
  m.finish(t, [b, { ...a, bdf: { bus: 8, device: 0, function: 0 } }], success, true);
  assert.equal(m.read([a, b], a.id).history, null);
  m.finish(t, [a, b], success, true);
  assert.equal(m.read([a, b], a.id).history, null);
  assert.equal(m.begin([a, { ...b, deviceKeys: [a.deviceKey] }], a.id, { gpuVoltOffsetV: 0 }), null);
  assert.equal(m.begin([{ ...a, identityAmbiguous: true }], a.id, { gpuVoltOffsetV: 0 }), null);
  assert.equal(m.read([a, b], b.id).history, null);
});

test('external activity invalidates evidence and pending completions', () => {
  const m = createAlchemistVoltageEvidence(); const a = gpu();
  const first = m.begin([a], a.id, { gpuVoltOffsetV: -0.1 }); m.finish(first, [a], success, true);
  const pending = m.begin([a], a.id, { gpuVoltOffsetV: -0.2 });
  m.invalidate([a], a.id);
  m.finish(pending, [a], success, true);
  assert.equal(m.read([a], a.id).history, null);
  assert.equal(m.read([a], a.id).status, 'uncertain');
});

test('ambiguous inventory invalidates previously cached evidence rather than reviving it later', () => {
  const m = createAlchemistVoltageEvidence(); const a = gpu();
  const token = m.begin([a], a.id, { gpuVoltOffsetV: -0.1 }); m.finish(token, [a], success, true);
  assert.equal(m.read([a, { ...gpu(4), deviceKeys: [a.deviceKey] }], a.id).history, null);
  assert.equal(m.read([a], a.id).history, null);
});

test('invalidation keeps dispatched requests exclusive until their own completion', () => {
  for (const invalidate of [
    (m, a) => m.invalidate([a], a.id),
    (m, a) => m.invalidate([{ ...a, luid: 'changed' }], a.id),
    (m) => m.invalidateAll(),
    (m, a) => m.read([a, { ...gpu(4), deviceKeys: [a.deviceKey] }], a.id),
  ]) {
    const m = createAlchemistVoltageEvidence(); const a = gpu();
    const first = m.begin([a], a.id, { gpuVoltOffsetV: -0.1 });
    invalidate(m, a);
    assert.equal(m.begin([a], a.id, { gpuVoltOffsetV: -0.2 }), null);
    assert.equal(m.begin([{ ...a, luid: 'changed' }], a.id, { gpuVoltOffsetV: -0.2 }), null);
    m.finish(first, [a], success, true);
    assert.equal(m.read([a], a.id).history, null);
    const second = m.begin([a], a.id, { gpuVoltOffsetV: -0.2 });
    assert.notEqual(second, null);
    m.finish(second, [a], success, true);
    m.finish(first, [a], success, true);
    assert.equal(m.read([a], a.id).history, -0.2);
  }
});

test('invalidation preserves independent device guards through either completion order', () => {
  for (const reverse of [false, true]) {
    const m = createAlchemistVoltageEvidence(); const a = gpu(); const b = gpu(4);
    const first = m.begin([a, b], a.id, { gpuVoltOffsetV: -0.1 });
    const second = m.begin([a, b], b.id, { gpuVoltOffsetV: -0.2 });
    m.invalidateAll();
    const operations = reverse ? [[b, second], [a, first]] : [[a, first], [b, second]];
    for (const [device, token] of operations) {
      assert.equal(m.begin([a, b], device.id, { gpuVoltOffsetV: 0 }), null);
      m.finish(token, [a, b], success, true);
      assert.equal(m.read([a, b], device.id).history, null);
      const next = m.begin([a, b], device.id, { gpuVoltOffsetV: 0 });
      assert.notEqual(next, null);
      m.finish(next, [a, b], success, true);
    }
  }
});
