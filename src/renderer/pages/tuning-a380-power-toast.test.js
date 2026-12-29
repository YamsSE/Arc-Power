import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

test('a380 power success toast uses the pair detail when the driver scalar differs', () => {
  const source = readFileSync(new URL('./tuning.ts', import.meta.url), 'utf8');
  const start = source.indexOf("key === 'powerLimitW' && 'pairVerified' in per && per.pairVerified === true");
  assert.notEqual(start, -1, 'powerLimitW success toast must read per.message');
  const branch = source.slice(start, start + 500);
  assert.match(branch, /per.message/);
  assert.ok(branch.includes('formatControlValue(wanted, key, range, caps.deviceName)'));
  assert.doesNotMatch(branch, /slider clamps/);
});
