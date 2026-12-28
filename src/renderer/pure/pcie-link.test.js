import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { formatPcieLink, pcieLinkForIdentity, pcieLinkLookupForIdentity, pcieLinkTooltip, pcieUnknownText, validPcieLink } from './pcie-link.ts';

const link = (currentSpeed, currentWidth, maxSpeed, maxWidth) => ({ currentSpeed, currentWidth, maxSpeed, maxWidth });

test('formats every PCIe generation and width boundary', () => {
  for (let speed = 1; speed <= 6; speed += 1) {
    assert.equal(formatPcieLink(link(speed, 16, speed, 16)), '@ PCIe ' + speed + '.0 x16');
  }
  for (const width of [1, 2, 4, 8, 12, 16, 32]) {
    assert.equal(formatPcieLink(link(4, width, 4, width)), '@ PCIe 4.0 x' + width);
  }
  for (const bad of [link(0, 16, 0, 16), link(7, 16, 7, 16), link(4, 0, 4, 0),
    link(4, 3, 4, 3), link(4, 5, 4, 5), link(4, 64, 4, 64),
    null, undefined, {}, 'PCIe']) {
    assert.equal(formatPcieLink(bad), null, JSON.stringify(bad));
  }
});

test('the unpopulated all-default block is not a link', () => {
  assert.equal(validPcieLink(link(1, 1, 1, 1)), null);
  assert.equal(formatPcieLink(link(1, 1, 1, 1)), null);
});

test('a raw 1.0 x1 current link needs a corroborating higher maximum', () => {
  assert.equal(formatPcieLink(link(1, 1)), null);
  assert.equal(formatPcieLink(link(1, 1, 0, 0)), null);
  assert.equal(formatPcieLink(link(1, 1, 1, 1)), null);
  assert.equal(formatPcieLink(link(1, 1, 1, 16)), '@ PCIe 1.0 x1');
  assert.deepEqual(validPcieLink(link(1, 1, 4, 16)),
    { currentSpeed: 1, currentWidth: 1, maxSpeed: 4, maxWidth: 16 });
});

test('current and max stay separate; max appears only when verified', () => {
  assert.deepEqual(validPcieLink(link(4, 8, 4, 16)),
    { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 });
  assert.equal(pcieLinkTooltip(link(4, 8, 4, 16)),
    'Current: PCIe 4.0 x8; max: PCIe 4.0 x16. Last system-info snapshot; the link may downtrain at idle and is not polled live.');
  // Max below/equal-narrower than current is dropped, never shown.
  assert.deepEqual(validPcieLink(link(5, 16, 4, 16)), { currentSpeed: 5, currentWidth: 16, maxSpeed: null, maxWidth: null });
  assert.equal(pcieLinkTooltip(link(5, 16, 4, 16)), 'Current: PCIe 5.0 x16. Last system-info snapshot; the link may downtrain at idle and is not polled live.');
  // An invalid max never replaces current.
  assert.equal(pcieLinkTooltip(link(3, 8, 0, 0)), 'Current: PCIe 3.0 x8. Last system-info snapshot; the link may downtrain at idle and is not polled live.');
});

const controller = (name, pnp, pcie) => ({ name, vramBytes: null, pnpDeviceId: pnp, rebarActive: null, pcie });

test('joins each GPU to its own controller by unique identity, not array order', () => {
  const controllers = [
    controller('GPU B', 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000002', link(4, 8, 4, 16)),
    controller('GPU A', 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000001', link(3, 16, 4, 16)),
  ];
  const gpuA = { deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0', osController: { pnpDeviceId: controllers[1].pnpDeviceId } };
  const gpuB = { deviceKey: 'pci:0x00008086:0x0000e20b@4:0.0', osController: { pnpDeviceId: controllers[0].pnpDeviceId } };
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuA, controllers)), '@ PCIe 3.0 x16');
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuB, controllers)), '@ PCIe 4.0 x8');
  // Reversing the controller order changes nothing.
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuA, [...controllers].reverse())), '@ PCIe 3.0 x16');
});

test('duplicate or missing identities fail closed instead of borrowing a link', () => {
  const pnp = 'PCI\\VEN_8086&DEV_E20B';
  const duplicates = [controller('one', pnp, link(4, 8, 4, 16)), controller('two', pnp, link(5, 16, 5, 16))];
  const device = { deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0', osController: { pnpDeviceId: pnp } };
  assert.equal(pcieLinkForIdentity(device, duplicates), null, 'duplicate controller identity is ambiguous');
  // A duplicated device key on the controller side is ambiguous too.
  const sharedKey = [{ ...controller('one', pnp, link(4, 8, 4, 16)), deviceKey: 'shared' },
    { ...controller('two', 'PCI\\VEN_8086&DEV_E20B2', link(5, 16, 5, 16)), deviceKey: 'shared' }];
  assert.equal(pcieLinkForIdentity({ deviceKey: 'shared' }, sharedKey), null);
  // Several device keys are aliases of ONE adapter, not ambiguity: a unique
  // PNP identity may still bind it.
  assert.equal(formatPcieLink(pcieLinkForIdentity({ deviceKeys: ['a', 'b'], osController: { pnpDeviceId: pnp } },
    [controller('one', pnp, link(4, 8, 4, 16))])), '@ PCIe 4.0 x8');
  assert.equal(pcieLinkForIdentity(null, duplicates), null);
  assert.equal(pcieLinkForIdentity(device, []), null);
  // A matched controller without a link yields nothing (no fabricated value).
  assert.equal(pcieLinkForIdentity(device, [controller('one', pnp, null)]), null);
});

test('PCI pair plus location is used only when both halves exist', () => {
  const controllers = [{
    name: 'Arc', vramBytes: null, pnpDeviceId: 'PCI\\VEN_8086&DEV_56A5', rebarActive: null,
    locationInfo: 'PCI bus 9, device 0, function 0', pcie: link(4, 8, 4, 16),
  }];
  const device = { pciVendorId: '0x00008086', pciDeviceId: '0x000056a5', bdf: { bus: 9, device: 0, function: 0 } };
  assert.equal(formatPcieLink(pcieLinkForIdentity(device, controllers)), '@ PCIe 4.0 x8');
  // A different location never matches, even with the same PCI pair.
  assert.equal(pcieLinkForIdentity({ ...device, bdf: { bus: 8, device: 0, function: 0 } }, controllers), null);
  // Pair-only (no BDF on either side) is deliberately refused.
  assert.equal(pcieLinkForIdentity({ pciVendorId: '0x00008086', pciDeviceId: '0x000056a5' },
    [{ ...controllers[0], locationInfo: null }]), null);
});

test('a unique identity match without a link never falls through to another controller', () => {
  const controllers = [
    { ...controller('matched', null, null), deviceKey: 'shared' },
    controller('fallback', 'PCI\\VEN_8086&DEV_E20B', link(4, 8, 4, 16)),
  ];
  const device = { deviceKey: 'shared', osController: { pnpDeviceId: 'PCI\\VEN_8086&DEV_E20B' } };
  assert.equal(pcieLinkForIdentity(device, controllers), null,
    'the unique key match owns the answer even when it has no link');
  // Ambiguity at a strategy also fails closed instead of trying a weaker one.
  const ambiguous = [
    { ...controller('a', null, null), deviceKey: 'shared' },
    { ...controller('b', null, link(3, 16, 3, 16)), deviceKey: 'shared' },
  ];
  assert.equal(pcieLinkForIdentity({ deviceKey: 'shared' }, ambiguous), null);
});

test('PNP identity comparison is case-insensitive on both sides', () => {
  const controllers = [controller('gpu', 'pci\\ven_8086&dev_e20b', link(4, 8, 4, 16))];
  assert.equal(formatPcieLink(pcieLinkForIdentity({ osController: { pnpDeviceId: 'PCI\\VEN_8086&DEV_E20B' } }, controllers)),
    '@ PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity({ pnpDeviceId: 'pci\\ven_8086&dev_e20b' }, controllers)),
    '@ PCIe 4.0 x8');
});

test('both dashboard GPU rows keep one direct value span for the name and PCIe suffix', () => {
  const source = readFileSync(new URL('../pages/dashboard.ts', import.meta.url), 'utf8');
  const rowBodies = [...source.matchAll(/'data-label': 'GPU' \}, \[\r?\n([\s\S]*?)\r?\n\s*\]\)/g)]
    .map((match) => match[1]);
  assert.equal(rowBodies.length, 2, 'both GPU card branches');
  for (const body of rowBodies) {
    // One direct span wraps everything; the suffix is nested inside it.
    assert.match(body, /^\s*el\('span', \{ class: 'kv-gpu-identity' \}, \[/);
    assert.match(body, /\.\.\.pcieNameSuffix\(/);
    // The regressing shape was a sibling span / sibling suffix: never again.
    assert.doesNotMatch(body, /el\('span', \{ text: displayName \}\)/);
    assert.doesNotMatch(body, /el\('span', \{ text: s\.osGpu\?\.name \?\? '-' \}\)/);
    const suffix = body.indexOf('...pcieNameSuffix');
    assert.doesNotMatch(body.slice(suffix), /el\('span'/, 'nothing follows the suffix inside the wrapper');
  }
});

test('an ancestor-sourced link is attributed and never called the GPU endpoint link', () => {
  const parent = { ...link(4, 8, 4, 16), source: 'parent', endpoint: false };
  const tooltip = pcieLinkTooltip(parent);
  assert.match(tooltip, /reported by parent \(ancestor link may differ from the GPU endpoint\)/);
  assert.match(tooltip, /max: PCIe 4\.0 x16 \(same source\)/);
  const endpoint = { ...link(4, 8, 4, 16), source: 'endpoint', endpoint: true };
  assert.doesNotMatch(pcieLinkTooltip(endpoint), /reported by/);
});

test('lookup reasons distinguish join failure from missing or invalid link data', () => {
  const pnp = 'PCI\\VEN_8086&DEV_E20B';
  const device = { osController: { pnpDeviceId: pnp } };
  assert.equal(pcieLinkLookupForIdentity(device, []).reason, 'no-controller');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, null), controller('b', pnp, null)]).reason, 'ambiguous');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, null)]).reason, 'no-link');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, link(null, null, 4, 16))]).reason, 'max-only');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, { ...link(1, 1, 1, 1), reason: 'uncorroborated-gen1x1' })]).reason, 'unconfirmed-gen1x1');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, { ...link(4, 8, 4, 16), reason: 'invalid-type-or-size' })]).reason, 'invalid');
  const matched = pcieLinkLookupForIdentity(device, [controller('a', pnp, link(4, 8, 4, 16))]);
  assert.equal(matched.reason, 'matched');
  assert.equal(formatPcieLink(matched.link), '@ PCIe 4.0 x8');
});

test('pnp aliases match case-insensitively including the pnp: prefix form', () => {
  const controllers = [controller('gpu', 'pci\\ven_8086&dev_e20b', link(4, 8, 4, 16))];
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { deviceKeys: ['pnp:PCI\\VEN_8086&DEV_E20B'] }, controllers)), '@ PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { deviceKeys: ['pnp:pci\\ven_8086&dev_e20b'] }, controllers)), '@ PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { osController: { pnpDeviceId: 'Pnp:PCI\\Ven_8086&Dev_E20B' } }, controllers)), '@ PCIe 4.0 x8');
});

test('two identical models never exchange their links, in either order', () => {
  const pnpA = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_0001';
  const pnpB = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_0002';
  const controllers = [controller('same', pnpA, link(4, 8, 4, 16)), controller('same', pnpB, link(3, 16, 4, 16))];
  const deviceA = { osController: { pnpDeviceId: pnpA } };
  const deviceB = { osController: { pnpDeviceId: pnpB } };
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceA, controllers)), '@ PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceB, controllers)), '@ PCIe 3.0 x16');
  const reversed = [...controllers].reverse();
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceA, reversed)), '@ PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceB, reversed)), '@ PCIe 3.0 x16');
});

test('the inline span shares the CPU frequency accent styling and is not a pill', () => {
  const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
  const rule = css.match(/\.kv-live-freq,\s*\.kv-static-freq,\s*\.kv-pcie-link\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(rule, /font-family:\s*var\(--mono\)/);
  assert.match(rule, /color:\s*var\(--accent\)/);
  assert.match(rule, /font-weight:\s*650/);
  assert.doesNotMatch(rule, /rebar-pill|status-ok|status-error|background/);
});

test('shared canonical/legacy controller shapes resolve through the real lookup', () => {
  const fixture = JSON.parse(readFileSync(new URL('../../../src-tauri/src/backend/fixtures/pcie-controller-shapes.json', import.meta.url), 'utf8'));
  assert.ok(fixture.cases.length >= 9, 'shared fixture carries the canonical and legacy cases');
  for (const entry of fixture.cases) {
    const lookup = pcieLinkLookupForIdentity(entry.device, [entry.controller]);
    assert.equal(lookup.reason, entry.expected.reason, entry.name);
    assert.deepEqual(lookup.link, entry.expected.link, entry.name);
    assert.equal(formatPcieLink(lookup.link), entry.expected.format, entry.name);
    if (entry.expected.tooltip) assert.equal(pcieLinkTooltip(lookup.link), entry.expected.tooltip, entry.name);
    if (entry.expected.tooltipFragment) assert.ok(pcieLinkTooltip(lookup.link)?.includes(entry.expected.tooltipFragment), entry.name);
    if (entry.expected.unknownFragment) assert.ok(pcieUnknownText(lookup.reason).includes(entry.expected.unknownFragment), entry.name);
    console.log('[preview] ' + entry.name + ' -> ' + lookup.reason + ' | ' + (formatPcieLink(lookup.link) ?? pcieUnknownText(lookup.reason)));
  }
});

