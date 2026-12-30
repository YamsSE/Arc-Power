import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import ts from 'typescript';
import { dashboardGpuOrder } from '../pure/dashboard.ts';

const source = readFileSync(new URL('./header.ts', import.meta.url), 'utf8');
const functionMatch = source.match(/function headerGpuBadges\([\s\S]*?\n\}/);
assert.ok(functionMatch, 'headerGpuBadges exists');
const functionJs = ts.transpileModule(functionMatch[0], {
  compilerOptions: { target: ts.ScriptTarget.ES2022 },
}).outputText;
const headerGpuBadges = vm.runInNewContext(`${functionJs}; headerGpuBadges`, {
  dashboardGpuOrder,
  chipLabelGpu: (name) => name,
});
const badgePairs = (devices, deviceId) =>
  headerGpuBadges(devices, deviceId).map((badge) => [badge.index, badge.label]);

const a770 = {
  id: 0,
  name: 'Intel Arc A770',
  pciVendorId: '0x8086',
  pciDeviceId: '0x56a0',
  bdf: { bus: 1, device: 0, function: 0 },
  displayActive: true,
};
const b580 = {
  id: 1,
  name: 'Intel Arc B580',
  pciVendorId: '0x8086',
  pciDeviceId: '0xe20b',
  bdf: { bus: 2, device: 0, function: 0 },
  displayActive: false,
};

test('header GPU pills keep the default display-active order when no focus is set', () => {
  assert.deepEqual(badgePairs([a770, b580]), [[1, 'A770'], [2, 'B580']]);
  assert.deepEqual(badgePairs([a770, b580], null), [[1, 'A770'], [2, 'B580']]);
});

test('header GPU pills follow the focused deviceId like Dashboard cards', () => {
  assert.deepEqual(badgePairs([a770, b580], b580.id), [[1, 'B580'], [2, 'A770']]);
});

test('GpuHeader passes the focused deviceId and stale focus comments are gone', () => {
  assert.match(source, /return dashboardGpuOrder\(devices, deviceId\)\.devices\.map/);
  assert.match(source, /headerGpuBadges\(s\.devices, s\.deviceId\)/);
  assert.doesNotMatch(source, /Tuning and Graphics own focus|without making\s*\n?\s*any one adapter look globally focused/);
});