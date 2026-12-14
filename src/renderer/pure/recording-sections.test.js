import test from 'node:test';
import assert from 'node:assert/strict';
import { readRecordingSectionCollapsed, writeRecordingSectionCollapsed } from './recording-sections.ts';

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    map,
  };
}

const IDS = ['capture', 'quality', 'replay', 'files', 'audio'];

test('recording sections default to expanded', () => {
  const storage = fakeStorage();
  for (const id of IDS) assert.equal(readRecordingSectionCollapsed(id, storage), false, id);
});

test('recording section collapse round-trips per section', () => {
  const storage = fakeStorage();
  for (const id of IDS) {
    writeRecordingSectionCollapsed(id, true, storage);
    assert.equal(readRecordingSectionCollapsed(id, storage), true, id);
  }
  for (const id of IDS) assert.equal(storage.map.get(`arcpower.recording.${id}Collapsed.v1`), 'true', id);
  writeRecordingSectionCollapsed('quality', false, storage);
  assert.equal(readRecordingSectionCollapsed('quality', storage), false);
  assert.equal(readRecordingSectionCollapsed('capture', storage), true);
  assert.equal(readRecordingSectionCollapsed('audio', storage), true);
});

test('garbage stored recording values read as expanded, never collapsed', () => {
  for (const raw of ['1', 'yes', 'TRUE', 'collapsed', '']) {
    const storage = fakeStorage({ 'arcpower.recording.captureCollapsed.v1': raw });
    assert.equal(readRecordingSectionCollapsed('capture', storage), false, raw);
  }
});

test('unavailable storage falls back to expanded and swallows writes', () => {
  const broken = {
    getItem: () => { throw new Error('denied'); },
    setItem: () => { throw new Error('denied'); },
  };
  assert.equal(readRecordingSectionCollapsed('audio', broken), false);
  assert.doesNotThrow(() => writeRecordingSectionCollapsed('audio', true, broken));
});
