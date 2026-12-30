import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dashboardGpuOrder, gpuSectionLabel } from '../pure/dashboard.ts';

const pageSource = readFileSync(new URL('./dashboard.ts', import.meta.url), 'utf8');

/** Two-row desktop inventory: an integrated APU listed first and a discrete
 *  card second. Both arrive with the OS row's `integrated: false`; the name
 *  rule classifies the APU. */
const apu = {
  id: 0,
  name: 'AMD Radeon(TM) Graphics',
  pciVendorId: '0x00001002',
  pciDeviceId: '0x0000164e',
  bdf: { bus: 12, device: 0, function: 0 },
  deviceKey: 'pnp:PCI\\VEN_1002&DEV_164E',
  integrated: false,
  synthetic: true,
  backendKind: 'os',
  displayActive: null,
};
const dgpu = {
  id: 1,
  name: 'AMD Radeon RX 9070 XT',
  pciVendorId: '0x00001002',
  pciDeviceId: '0x00007550',
  bdf: { bus: 3, device: 0, function: 0 },
  deviceKey: 'pnp:PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE',
  integrated: false,
  synthetic: true,
  backendKind: 'os',
  displayActive: null,
};

test('explicit focused deviceId leads order and hero before the display-active fallback', () => {
  const order = dashboardGpuOrder([{ ...apu, displayActive: true }, dgpu], dgpu.id);
  assert.equal(order.selected?.id, dgpu.id);
  assert.deepEqual(order.devices.map((device) => device.id), [dgpu.id, apu.id]);
  assert.equal(gpuSectionLabel(0, order.count), 'GPU 1');
  assert.equal(gpuSectionLabel(1, order.count), 'GPU 2');
});

test('an integrated adapter focused from the selector leads even over a discrete card', () => {
  const order = dashboardGpuOrder([apu, dgpu], apu.id);
  assert.equal(order.selected?.id, apu.id);
  assert.deepEqual(order.devices.map((device) => device.id), [apu.id, dgpu.id]);
});

test('without explicit focus the display-active adapter remains the default', () => {
  const order = dashboardGpuOrder([apu, { ...dgpu, displayActive: true }], null);
  assert.equal(order.selected?.id, dgpu.id);
  assert.deepEqual(order.devices.map((device) => device.id), [dgpu.id, apu.id]);
});

test('a stale focused id falls back to the display-active adapter', () => {
  const order = dashboardGpuOrder([{ ...apu, displayActive: true }, dgpu], 99);
  assert.equal(order.selected?.id, apu.id);
  assert.deepEqual(order.devices.map((device) => device.id), [apu.id, dgpu.id]);
});

test('an explicit displayActiveId still outranks focused deviceId', () => {
  const order = dashboardGpuOrder([apu, dgpu], dgpu.id, apu.id);
  assert.equal(order.selected?.id, apu.id);
  assert.deepEqual(order.devices.map((device) => device.id), [apu.id, dgpu.id]);
});

test('Dashboard selector and card/pulse numbering share the focused enumeration', () => {
  assert.match(pageSource, /buildDeviceSelect\(ctx\.store, \(id\) => void ctx\.selectDevice\?\.\(id\)\)/);
  assert.match(pageSource, /side: gpuFocusSide\(\{[\s\S]*?deviceSelect,[\s\S]*?\}\),/);
  assert.match(pageSource, /const gpuOrder = dashboardGpuOrder\(s\.devices, s\.deviceId\);/);
  assert.match(pageSource, /const device = dashboardDevices\[0\] \?\? null;/);
  assert.match(pageSource, /dashboardGpuCard\(device, 0, gpuOrder\.count,/);
  assert.match(pageSource, /dashboardDevices\.slice\(1\)\.map\(\(gpu, index\) => dashboardGpuCard\(gpu, index \+ 1, gpuOrder\.count,/);
  // The pulse lane is the selected adapter from the same order, so its label
  // and the focused card number cannot drift apart.
  assert.match(pageSource, /const gpuOrder = dashboardGpuOrder\(state\.devices, state\.deviceId\);/);
  assert.match(pageSource, /const devices = gpuOrder\.devices;/);
  assert.match(pageSource, /const activeDevice = gpuOrder\.selected;/);
  assert.match(pageSource, /const activeIndex = activeDevice \? devices\.findIndex\(\(device\) => device\.id === activeDevice\.id\) : -1;/);
  assert.match(pageSource, /label: `GPU \$\{activeIndex >= 0 \? activeIndex \+ 1 : 1\}`/);
  assert.match(pageSource, /const activeDevice = dashboardGpuOrder\(state\.devices, state\.deviceId\)\.selected;/);
});
