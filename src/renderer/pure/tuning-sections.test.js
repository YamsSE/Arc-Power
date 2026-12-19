import test from 'node:test';
import assert from 'node:assert/strict';
import { readTuningSectionCollapsed, writeTuningSectionCollapsed } from './tuning-sections.ts';

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    map,
  };
}

test('tuning sections default to expanded', () => {
  const storage = fakeStorage();
  assert.equal(readTuningSectionCollapsed('controls', storage), false);
  assert.equal(readTuningSectionCollapsed('fanEditor', storage), false);
});

test('tuning section collapse round-trips per section', () => {
  const storage = fakeStorage();
  writeTuningSectionCollapsed('controls', true, storage);
  assert.equal(readTuningSectionCollapsed('controls', storage), true);
  assert.equal(readTuningSectionCollapsed('fanEditor', storage), false);
  writeTuningSectionCollapsed('fanEditor', true, storage);
  writeTuningSectionCollapsed('controls', false, storage);
  assert.equal(readTuningSectionCollapsed('controls', storage), false);
  assert.equal(readTuningSectionCollapsed('fanEditor', storage), true);
});

test('garbage stored values read as expanded, never collapsed', () => {
  for (const raw of ['1', 'yes', 'TRUE', 'collapsed', '']) {
    const storage = fakeStorage({ 'arcpower.tuning.controlsCollapsed.v1': raw });
    assert.equal(readTuningSectionCollapsed('controls', storage), false, raw);
  }
});

test('unavailable storage falls back to expanded and swallows writes', () => {
  const broken = {
    getItem: () => { throw new Error('denied'); },
    setItem: () => { throw new Error('denied'); },
  };
  assert.equal(readTuningSectionCollapsed('fanEditor', broken), false);
  assert.doesNotThrow(() => writeTuningSectionCollapsed('fanEditor', true, broken));
});
