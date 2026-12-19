import test from 'node:test';
import assert from 'node:assert/strict';
import {
  SNOW_PREFERENCE_KEY,
  isChristmasSeason,
  readSnowPreference,
  resolveSnowPreference,
  writeSnowPreference,
} from './christmas.ts';

const at = (iso) => new Date(iso);

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => map.set(key, String(value)),
    map,
  };
}

test('season starts Nov 1 00:00 and ends after Feb 1 23:59:59.999', () => {
  assert.equal(isChristmasSeason(at('2026-10-31T23:59:59.999')), false);
  assert.equal(isChristmasSeason(at('2026-11-01T00:00:00.000')), true);
  assert.equal(isChristmasSeason(at('2026-11-01T12:00:00.000')), true);
  assert.equal(isChristmasSeason(at('2026-12-25T09:30:00.000')), true);
  assert.equal(isChristmasSeason(at('2027-01-01T00:00:00.000')), true);
  assert.equal(isChristmasSeason(at('2027-01-31T23:59:59.999')), true);
  assert.equal(isChristmasSeason(at('2027-02-01T00:00:00.000')), true);
  assert.equal(isChristmasSeason(at('2027-02-01T23:59:59.999')), true);
  assert.equal(isChristmasSeason(at('2027-02-02T00:00:00.000')), false);
  assert.equal(isChristmasSeason(at('2026-03-15T12:00:00.000')), false);
  assert.equal(isChristmasSeason(at('2026-06-15T12:00:00.000')), false);
  assert.equal(isChristmasSeason(new Date(Number.NaN)), false);
});

test('year rollover keeps one continuous season', () => {
  assert.equal(isChristmasSeason(at('2026-12-31T23:59:59.999')), true);
  assert.equal(isChristmasSeason(at('2027-01-01T00:00:00.000')), true);
  assert.equal(isChristmasSeason(at('2027-02-02T00:00:00.000')), false);
  assert.equal(isChristmasSeason(at('2027-11-01T00:00:00.000')), true);
});

test('stored preference only mutes the effect during the season', () => {
  const winter = at('2026-12-24T18:00:00.000');
  const summer = at('2026-07-04T18:00:00.000');
  assert.equal(resolveSnowPreference(undefined, winter), true);
  assert.equal(resolveSnowPreference(null, winter), true);
  assert.equal(resolveSnowPreference('1', winter), true);
  assert.equal(resolveSnowPreference('garbage', winter), true);
  assert.equal(resolveSnowPreference('0', winter), false);
  for (const stored of [undefined, null, '0', '1', 'garbage']) {
    assert.equal(resolveSnowPreference(stored, summer), false, String(stored));
  }
});

test('storage helpers round-trip and swallow failures', () => {
  const storage = fakeStorage();
  assert.equal(readSnowPreference(storage), null);
  writeSnowPreference(false, storage);
  assert.equal(storage.map.get(SNOW_PREFERENCE_KEY), '0');
  assert.equal(readSnowPreference(storage), '0');
  writeSnowPreference(true, storage);
  assert.equal(storage.map.get(SNOW_PREFERENCE_KEY), '1');
  const broken = {
    getItem: () => { throw new Error('denied'); },
    setItem: () => { throw new Error('denied'); },
  };
  assert.equal(readSnowPreference(broken), null);
  assert.doesNotThrow(() => writeSnowPreference(true, broken));
});
