import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  PcieCheckState, formatPcieCheckReply, invalidPcieCheckView, normalizePcieCheckReply,
  pcieCheckEligible, pcieCheckRequestForDevice,
} from './pcie-check.ts';

const fixture = JSON.parse(readFileSync(new URL('../../../src-tauri/src/backend/fixtures/pcie-check-replies.json', import.meta.url), 'utf8'));
const device = fixture.request.device;
const request = pcieCheckRequestForDevice(device, fixture.request.generation);

test('shared one-shot reply fixture normalizes and previews honestly', () => {
  assert.ok(request, 'fixture request is eligible');
  for (const entry of fixture.cases) {
    const normalized = normalizePcieCheckReply(entry.reply, request);
    assert.ok(normalized, entry.name + ' normalizes');
    const view = formatPcieCheckReply(normalized);
    assert.equal(view.kind, entry.expected.kind, entry.name);
    assert.equal(view.primaryBefore + (view.linkText ?? '') + view.primaryAfter,
      entry.expected.primary, entry.name);
    assert.equal(view.linkText, entry.expected.linkText, entry.name);
    assert.ok(view.detail.includes(entry.expected.detailFragment), entry.name + ': ' + view.detail);
    assert.doesNotMatch(view.announcement, /\blive\b|real-time/i, entry.name);
    console.log('[preview] ' + entry.name + ' -> ' + view.announcement);
  }
});

test('eligibility is Intel discrete with canonical key, PNP and nonzero BDF only', () => {
  assert.equal(pcieCheckEligible(device), true);
  assert.equal(pcieCheckRequestForDevice(device, 1).vendorId, 0x8086);
  assert.equal(pcieCheckRequestForDevice(device, 1).bdf.domain, null, 'OS BDF never assumes domain 0');
  const withDomain = pcieCheckRequestForDevice({ ...device, bdf: { domain: 2, bus: 3, device: 0, function: 0 } }, 1);
  assert.equal(withDomain.bdf.domain, 2, 'an explicit trusted domain is preserved');
  for (const [name, bad] of [
    ['non-Intel', { ...device, pciVendorId: '0x10de' }],
    ['integrated', { ...device, integrated: true }],
    ['mobile', { ...device, mobile: true }],
    ['zero BDF', { ...device, bdf: { bus: 0, device: 0, function: 0 } }],
    ['missing BDF', { ...device, bdf: null }],
    ['bad BDF', { ...device, bdf: { bus: 256, device: 0, function: 0 } }],
    ['missing key', { ...device, deviceKey: null }],
    ['missing PNP', { ...device, osController: { pnpDeviceId: null, driverVersion: 'x' }, deviceKeys: [] }],
    ['ambiguous PNP aliases', { ...device, osController: { pnpDeviceId: null, driverVersion: 'x' },
      deviceKeys: ['pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_0001', 'pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_0002'] }],
    ['missing device id', { ...device, pciDeviceId: null }],
  ]) {
    assert.equal(pcieCheckEligible(bad), false, name);
  }
  assert.equal(pcieCheckRequestForDevice(device, 0), null, 'generation starts at 1');
});

test('PNP identity is canonicalized and the request carries no extra identity', () => {
  // Windows PNP ids are case-insensitive and may carry incidental whitespace:
  // aliases that differ only in case/space are ONE identity, not an ambiguity.
  const aliased = pcieCheckRequestForDevice({
    ...device,
    osController: { pnpDeviceId: null, driverVersion: 'x' },
    deviceKeys: ['pnp:pci\\ven_8086&dev_e20b&subsys_00000000',
      'pnp: PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000 '],
  }, 1);
  assert.ok(aliased, 'case and whitespace variants are one alias');
  assert.equal(aliased.pnpDeviceId, 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000');
  const direct = pcieCheckRequestForDevice({
    ...device,
    osController: { pnpDeviceId: ' pci\\ven_8086&dev_e20b&subsys_00000000 ', driverVersion: 'x' },
  }, 1);
  assert.equal(direct.pnpDeviceId, 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000',
    'the direct PNP is canonical too');
  // Only the identity the one-shot driver read needs crosses the bridge.
  assert.deepEqual(Object.keys(aliased).sort(),
    ['bdf', 'deviceId', 'deviceKey', 'driverVersion', 'generation', 'pnpDeviceId', 'v', 'vendorId']);
  assert.doesNotMatch(JSON.stringify(aliased), /luid|serial|deviceKeys/i);
  assert.equal(pcieCheckRequestForDevice({
    ...device, osController: { pnpDeviceId: null }, deviceKeys: 'pnp:x',
  }, 1), null, 'a malformed alias list never throws and never invents identity');
});

test('reply normalization treats the backend reply as untrusted', () => {
  const ok = fixture.cases[0].reply;
  assert.ok(normalizePcieCheckReply({ ...ok, extra: 'ignored' }, request), 'unknown extra fields ignored');
  assert.equal(normalizePcieCheckReply({ ...ok, target: { ...ok.target, generation: 6 } }, request), null,
    'wrong generation');
  assert.equal(normalizePcieCheckReply({ ...ok, target: { ...ok.target, deviceKey: 'other' } }, request), null,
    'wrong device key');
  assert.equal(normalizePcieCheckReply({ ...ok, target: { ...ok.target, driverVersion: 'other' } }, request), null,
    'wrong driver version');
  assert.equal(normalizePcieCheckReply({ ...ok, target: { ...ok.target, bdf: { ...ok.target.bdf, bus: 4 } } }, request), null,
    'wrong BDF is discarded');
  assert.equal(normalizePcieCheckReply({ ...ok, target: { ...ok.target, bdf: null } }, request), null,
    'ok requires a target BDF');
  assert.ok(normalizePcieCheckReply(ok, request), 'a null request domain accepts the OS-reported domain');
  const explicitDomain = pcieCheckRequestForDevice({ ...device, bdf: { domain: 2, bus: 3, device: 0, function: 0 } }, 1);
  assert.equal(normalizePcieCheckReply(ok, explicitDomain), null,
    'an explicitly supplied domain must match exactly');
  assert.equal(normalizePcieCheckReply({ ...ok, current: { gen: 7, width: 8 } }, request), null,
    'invalid current is discarded');
  assert.equal(normalizePcieCheckReply({ ...ok, current: { gen: 4, width: 3 } }, request), null,
    'invalid current width');
  assert.equal(normalizePcieCheckReply({ ...ok, status: 'unknown' }, request), null,
    'ok requires good status');
  assert.equal(normalizePcieCheckReply({ ...ok, kind: 'status' }, request), null,
    'status requires a non-good status');
  assert.equal(normalizePcieCheckReply({ ...ok, source: 'electron' }, request), null);
  assert.equal(normalizePcieCheckReply({ ...ok, snapshot: false }, request), null);
  assert.equal(normalizePcieCheckReply({ ...ok, capturedAt: null }, request), null);
  // Invalid maximum is dropped, never substituted for current.
  const badMax = normalizePcieCheckReply({ ...ok, max: { gen: 7, width: 8 } }, request);
  assert.ok(badMax);
  assert.equal(badMax.max, null);
  assert.equal(badMax.current.gen, 4);
  // Inconsistent (lower/narrower) maximum is dropped; current never changes.
  const lowerMax = normalizePcieCheckReply({ ...ok, max: { gen: 4, width: 4 } }, request);
  assert.equal(lowerMax.max, null);
  assert.deepEqual(lowerMax.current, { gen: 4, width: 8 });
  const lowerGeneration = normalizePcieCheckReply({ ...ok, max: { gen: 3, width: 16 } }, request);
  assert.equal(lowerGeneration.max, null);
  // Equal maximum is retained as capability.
  const equalMax = normalizePcieCheckReply({ ...ok, max: { gen: 4, width: 8 } }, request);
  assert.deepEqual(equalMax.max, { gen: 4, width: 8 });
  // Uncorroborated 1x1 is downgraded to unknown and never shown as current.
  const one = normalizePcieCheckReply({ ...ok, current: { gen: 1, width: 1 }, max: { gen: 1, width: 1 } }, request);
  assert.equal(one.kind, 'unknown');
  assert.equal(one.reason, 'uncorroborated-gen1x1');
  assert.equal(one.current, null);
  assert.equal(one.max, null);
  const oneNoMax = normalizePcieCheckReply({ ...ok, current: { gen: 1, width: 1 }, max: null }, request);
  assert.equal(oneNoMax.kind, 'unknown');
  // Status, unsupported and error kinds fail closed on contradictory payloads.
  const statusReply = fixture.cases.find((entry) => entry.name === 'status-link-error').reply;
  assert.equal(normalizePcieCheckReply({ ...statusReply, current: { gen: 4, width: 8 } }, request), null);
  assert.equal(normalizePcieCheckReply({ ...statusReply, kind: 'status', status: 'bogus' }, request), null);
  const unsupported = fixture.cases.find((entry) => entry.name === 'unsupported-mock').reply;
  assert.equal(normalizePcieCheckReply({ ...unsupported, reason: 'made-up' }, request), null);
  const timeout = fixture.cases.find((entry) => entry.name === 'error-timeout').reply;
  assert.equal(normalizePcieCheckReply({ ...timeout, stillRunning: false }, request), null,
    'a timeout must report still-running');
  const driverError = { ...timeout, reason: 'driver-error' };
  assert.equal(normalizePcieCheckReply(driverError, request), null,
    'stillRunning is only valid for timeout/busy');
  const maxOnly = fixture.cases.find((entry) => entry.name === 'max-only').reply;
  assert.equal(normalizePcieCheckReply({ ...maxOnly, max: null }, request), null,
    'max-only without a valid maximum is discarded');
});

test('one-shot lifecycle keeps generations unique, discards stale replies and never transfers results', () => {
  const state = new PcieCheckState();
  const deviceA = { ...device, deviceKey: 'gpu-a' };
  const pnpB = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000002';
  const deviceB = { ...device, deviceKey: 'gpu-b', deviceKeys: ['pnp:' + pnpB],
    osController: { pnpDeviceId: pnpB, driverVersion: '32.0.101.9263' } };
  const first = state.begin(deviceA);
  assert.equal(first.generation, 1);
  assert.equal(state.begin(deviceA), null, 'a second click while loading starts nothing');
  const reply = { ...fixture.cases[0].reply, target: { ...fixture.cases[0].reply.target,
    deviceKey: 'gpu-a', generation: 1 } };
  const applied = state.apply(reply, deviceA);
  assert.equal(applied.outcome, 'applied');
  assert.equal(formatPcieCheckReply(applied.entry.reply).kind, 'ok');
  // Result never transfers to another card.
  assert.equal(state.get('gpu-b'), null);
  state.dismiss('gpu-a');
  assert.equal(state.get('gpu-a'), null);
  const second = state.begin(deviceA);
  assert.equal(second.generation, 2);
  // A stale reply for generation 1 is ignored and leaves the newer request loading.
  assert.deepEqual(state.apply(reply, deviceA), { outcome: 'ignored' });
  assert.equal(state.get('gpu-a').generation, 2);
  assert.equal(state.get('gpu-a').phase, 'loading');
  // A reply for another device key never touches this card.
  const other = { ...reply, target: { ...reply.target, deviceKey: 'gpu-b' } };
  assert.deepEqual(state.apply(other, deviceB), { outcome: 'ignored' });
  assert.equal(state.get('gpu-a').phase, 'loading');
  // A changed driver version clears the loading entry instead of applying.
  const changedDriver = { ...deviceA, driverVersion: '33.0.0.1' };
  assert.deepEqual(state.apply({ ...reply, target: { ...reply.target, generation: 2 } }, changedDriver),
    { outcome: 'stale', key: 'gpu-a', cleared: true });
  assert.equal(state.get('gpu-a'), null);
  // Failure clears/replaces prior values and is only accepted for the live generation.
  const third = state.begin(deviceA);
  assert.equal(third.generation, 3);
  assert.equal(state.fail('gpu-a', 2), false);
  assert.equal(state.fail('gpu-a', 3), true);
  assert.equal(state.get('gpu-a').invalid, true);
  assert.ok(invalidPcieCheckView().detail.includes('prior values were cleared'));
  // Prune removes missing cards and changed identities; a later request gets a fresh generation.
  assert.deepEqual(state.prune([]), ['gpu-a']);
  assert.equal(state.get('gpu-a'), null);
  const fourth = state.begin(deviceA);
  assert.equal(fourth.generation, 4);
  assert.equal(state.begin(deviceB).generation, 1, 'generation is per physical card');
  assert.deepEqual(state.prune([deviceA]), ['gpu-b']);
  state.clear();
  assert.equal(state.get('gpu-a'), null);
  const fifth = state.begin(deviceA);
  assert.equal(fifth.generation, 5, 'teardown never resets the generation counter');
  // An unattributable reply (no target at all) ends the waiting card honestly
  // instead of leaving it loading forever; it is never shown as a link.
  const unattributable = state.apply({ v: 1, kind: 'ok' }, deviceA);
  assert.equal(unattributable.outcome, 'invalid');
  assert.equal(unattributable.entry.generation, 5);
  assert.equal(unattributable.entry.invalid, true);
  assert.equal(unattributable.entry.reply, null);
  assert.deepEqual(state.apply(null, null), { outcome: 'ignored' });
});

test('copy pins one-shot snapshot wording, still-running truth and no polling language', () => {
  const okView = formatPcieCheckReply(normalizePcieCheckReply(fixture.cases[0].reply, request));
  assert.match(okView.detail, /One-shot snapshot captured 2023-11-14T22:13:20\.000Z/);
  assert.match(okView.detail, /not monitored/);
  assert.doesNotMatch(okView.announcement, /\blive\b|real-time|polled/i);
  const timeout = fixture.cases.find((entry) => entry.name === 'error-timeout').reply;
  const timeoutView = formatPcieCheckReply(normalizePcieCheckReply(timeout, request));
  assert.match(timeoutView.primaryBefore, /may still be running/);
  assert.match(timeoutView.primaryBefore, /not cancelled/);
  assert.equal(timeoutView.stillRunning, true);
  assert.doesNotMatch(timeoutView.announcement, /try again/i);
  const maxOnly = formatPcieCheckReply(normalizePcieCheckReply(
    fixture.cases.find((entry) => entry.name === 'max-only').reply, request));
  assert.equal(maxOnly.linkText, null, 'maximum is never rendered as the current link');
  assert.match(maxOnly.detail, /capability, not the current link/);
  const one = formatPcieCheckReply(normalizePcieCheckReply(
    fixture.cases.find((entry) => entry.name === 'ok-gen1x1-corroborated').reply, request));
  assert.match(one.primaryAfter, /may be idle or downtrained/);
  const mock = formatPcieCheckReply(normalizePcieCheckReply(
    fixture.cases.find((entry) => entry.name === 'unsupported-mock').reply, request));
  assert.match(mock.primaryBefore, /^Mock Intel driver:/);
  assert.ok(mock.detail.includes('not a real driver read'));
});

test('Dashboard, bridge and styles pin the explicit one-shot control and a11y contract', () => {
  const dashboard = readFileSync(new URL('../pages/dashboard.ts', import.meta.url), 'utf8');
  const check = readFileSync(new URL('./pcie-check.ts', import.meta.url), 'utf8');
  const preload = readFileSync(new URL('../../../src/preload.cjs', import.meta.url), 'utf8');
  const types = readFileSync(new URL('../arcpower.d.ts', import.meta.url), 'utf8');
  const ipcCore = readFileSync(new URL('../../../src/main/ipc-core.js', import.meta.url), 'utf8');
  const styles = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
  const contract = JSON.parse(readFileSync(new URL('../../../src-tauri/generated/bridge-contract.json', import.meta.url), 'utf8'));
  assert.ok(contract.invokeChannels.includes('pcie:check-link'));
  assert.ok(contract.roleChannels.main.includes('pcie:check-link'));
  assert.match(preload, /pcieCheckLink: \(request\) => ipcRenderer\.invoke\('pcie:check-link', request\)/);
  assert.match(types, /pcieCheckLink\(request: PcieCheckRequest\): Promise<PcieCheckReply>/);
  assert.match(ipcCore, /'pcie:check-link': async/);
  assert.match(ipcCore, /kind: 'unsupported'/);
  assert.ok((dashboard.match(/\.\.\.pcieCheckLaunch\(device\)/g) ?? []).length >= 2,
    'both GPU card branches mount the trigger');
  assert.ok((dashboard.match(/\.\.\.pcieCheckSupplement\(device\)/g) ?? []).length >= 2,
    'both GPU card branches mount the persistent status region and result row');
  assert.ok(dashboard.includes("const PCIE_CHECK_LABEL = 'Check PCIe link with the Intel driver (one-time read)';"));
  assert.ok(dashboard.includes("class: 'sr-only pcie-check-status', role: 'status', 'aria-live': 'polite', 'aria-atomic': 'true'"));
  assert.ok(dashboard.includes("launch.setAttribute('aria-disabled', 'true')"));
  assert.ok(!/launch\.disabled\s*=/.test(dashboard), 'loading keeps focus with aria-disabled, not disabled');
  assert.ok(dashboard.includes("api.pcieCheckLink(request)"));
  assert.ok(dashboard.includes("event.stopPropagation(); void runPcieCheck(eligible);"));
  assert.ok(dashboard.includes("if (pcieCheckState.get(key)?.phase === 'loading') return;"));
  assert.ok(dashboard.includes("key !== 'Escape'"));
  assert.ok(dashboard.includes("pcieCheckNodes(container, key).launches[0]?.focus()"));
  const runCheck = dashboard.slice(dashboard.indexOf('async function runPcieCheck'),
    dashboard.indexOf('function pcieCheckLaunch'));
  assert.doesNotMatch(runCheck, /setInterval|setTimeout/);
  assert.doesNotMatch(check, /setInterval|setTimeout/);
  assert.match(styles, /\.pcie-check-launch\s*\{[^}]*width:\s*24px;[^}]*height:\s*24px;/s);
  assert.match(styles, /\.pcie-check-link\s*\{[^}]*font-family:\s*var\(--mono\);[^}]*color:\s*var\(--accent\);[^}]*font-weight:\s*650;/s);
  assert.match(styles, /@media \(prefers-reduced-motion: reduce\)[\s\S]*\.pcie-check-spinner/);
  assert.match(styles, /@media \(forced-colors: active\)[\s\S]*\.pcie-check-launch/);
  assert.doesNotMatch(styles, /\.pcie-check-link[^}]*(?:rebar-pill|status-ok|status-error)/s,
    'the result link is not a status pill');
});

