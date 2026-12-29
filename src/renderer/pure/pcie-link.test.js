import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import {
  formatPcieDriverLink, formatPcieLink, normalizePcieDriverReply,
  pcieDriverEligible, pcieDriverLinkFromReply, pcieDriverLinkTooltip, pcieDriverRequestForDevice,
  pcieLinkForIdentity, pcieLinkLookupForIdentity, pcieLinkTooltip, pcieUnknownText, validPcieLink,
} from './pcie-link.ts';

const link = (currentSpeed, currentWidth, maxSpeed, maxWidth) => ({ currentSpeed, currentWidth, maxSpeed, maxWidth });
const WIDTHS = [1, 2, 4, 8, 12, 16, 32];
const SNAPSHOT_CAVEAT = '. From the last system-info snapshot. The link may downtrain at idle and is not polled live.';
const FORBIDDEN_TOOLTIP_TEXT = /max|maximum|capability|bandwidth|GB\/s|theoretical/i;
function assertCurrentOnlyTooltip(actual, expected, message) {
  assert.equal(actual, expected, message);
  assert.doesNotMatch(actual, FORBIDDEN_TOOLTIP_TEXT, message);
}

test('Gen6 formats the current generation and width', () => {
  for (const width of WIDTHS) {
    assert.equal(formatPcieLink(link(6, width, 6, width)), 'PCIe 6.0 x' + width);
  }
  assert.equal(formatPcieLink(link(6, 16, 4, 16)), 'PCIe 6.0 x16');
});

test('formats every PCIe generation and width boundary', () => {
  for (let speed = 1; speed <= 5; speed += 1) {
    assert.equal(formatPcieLink(link(speed, 16, speed, 16)),
      'PCIe ' + speed + '.0 x16');
  }
  assert.equal(formatPcieLink(link(6, 16, 6, 16)), 'PCIe 6.0 x16');
  for (const width of WIDTHS) {
    assert.equal(formatPcieLink(link(4, width, 4, width)),
      'PCIe 4.0 x' + width);
  }
  for (const bad of [link(0, 16, 0, 16), link(7, 16, 7, 16), link(4, 0, 4, 0),
    link(4, 3, 4, 3), link(4, 5, 4, 5), link(4, 64, 4, 64),
    null, undefined, {}, 'PCIe']) {
    assert.equal(formatPcieLink(bad), null, JSON.stringify(bad));
  }
});

test('known labels are exact PCIe generation/width text with no @ or extra wording', () => {
  const pcieSource = readFileSync(new URL('./pcie-link.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(pcieSource, /@\s*PCIe/);
  assert.equal(formatPcieLink(link(4, 8, 4, 16)), 'PCIe 4.0 x8');
  assert.equal(formatPcieLink(link(3, 16, 4, 16)), 'PCIe 3.0 x16');
  assert.equal(formatPcieLink(link(6, 16, 6, 16)), 'PCIe 6.0 x16');
  for (const text of [formatPcieLink(link(4, 8, 4, 16)), formatPcieLink(link(6, 16, 6, 16))]) {
    assert.doesNotMatch(text, /@/);
    assert.doesNotMatch(text, /gen/i);
    assert.doesNotMatch(text, FORBIDDEN_TOOLTIP_TEXT);
    assert.match(text, /^PCIe \d\.0 x\d+$/);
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
  assert.equal(formatPcieLink(link(1, 1, 1, 16)), 'PCIe 1.0 x1');
  assert.deepEqual(validPcieLink(link(1, 1, 4, 16)),
    { currentSpeed: 1, currentWidth: 1, maxSpeed: 4, maxWidth: 16 });
});

test('T1 endpoint tooltip shows only the current link', () => {
  assert.deepEqual(validPcieLink(link(4, 8, 4, 16)),
    { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 });
  assertCurrentOnlyTooltip(pcieLinkTooltip(link(4, 8, 4, 16)),
    'Current: PCIe 4.0 x8' + SNAPSHOT_CAVEAT);
  const endpoint = { ...link(4, 8, 4, 16), source: 'endpoint', endpoint: true };
  assert.equal(pcieLinkTooltip(endpoint), pcieLinkTooltip(link(4, 8, 4, 16)));
  assert.doesNotMatch(pcieLinkTooltip(endpoint), /reported by|same source/);
});

test('T2 tooltip stays current-only; bad max never replaces current', () => {
  assert.deepEqual(validPcieLink(link(5, 16, 4, 16)), { currentSpeed: 5, currentWidth: 16, maxSpeed: null, maxWidth: null });
  assertCurrentOnlyTooltip(pcieLinkTooltip(link(5, 16, 4, 16)),
    'Current: PCIe 5.0 x16' + SNAPSHOT_CAVEAT);
  // An invalid max never replaces current.
  assertCurrentOnlyTooltip(pcieLinkTooltip(link(3, 8, 0, 0)),
    'Current: PCIe 3.0 x8' + SNAPSHOT_CAVEAT);
  // Max below/equal-narrower than current is dropped, never shown.
  assertCurrentOnlyTooltip(pcieLinkTooltip(link(4, 16, 4, 8)),
    'Current: PCIe 4.0 x16' + SNAPSHOT_CAVEAT);
});

const controller = (name, pnp, pcie) => ({ name, vramBytes: null, pnpDeviceId: pnp, rebarActive: null, pcie });

test('joins each GPU to its own controller by unique identity, not array order', () => {
  const controllers = [
    controller('GPU B', 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000002', link(4, 8, 4, 16)),
    controller('GPU A', 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000001', link(3, 16, 4, 16)),
  ];
  const gpuA = { deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0', osController: { pnpDeviceId: controllers[1].pnpDeviceId } };
  const gpuB = { deviceKey: 'pci:0x00008086:0x0000e20b@4:0.0', osController: { pnpDeviceId: controllers[0].pnpDeviceId } };
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuA, controllers)), 'PCIe 3.0 x16');
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuB, controllers)), 'PCIe 4.0 x8');
  // Reversing the controller order changes nothing.
  assert.equal(formatPcieLink(pcieLinkForIdentity(gpuA, [...controllers].reverse())), 'PCIe 3.0 x16');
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
    [controller('one', pnp, link(4, 8, 4, 16))])), 'PCIe 4.0 x8');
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
  assert.equal(formatPcieLink(pcieLinkForIdentity(device, controllers)), 'PCIe 4.0 x8');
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
    'PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity({ pnpDeviceId: 'pci\\ven_8086&dev_e20b' }, controllers)),
    'PCIe 4.0 x8');
});

test('both dashboard GPU rows show the name only in one direct kv-gpu-name span', () => {
  const source = readFileSync(new URL('../pages/dashboard.ts', import.meta.url), 'utf8');
  const rowBodies = [...source.matchAll(/'data-label': 'GPU' \}, \[\r?\n([\s\S]*?)\r?\n\s*\]\)/g)]
    .map((match) => match[1]);
  assert.equal(rowBodies.length, 2, 'both GPU card branches');
  for (const body of rowBodies) {
    assert.match(body, /^\s*el\('span', \{ class: 'kv-gpu-name', text: /);
    assert.equal((body.match(/el\('span'/g) ?? []).length, 1, 'exactly one direct span');
    assert.doesNotMatch(body, /kv-gpu-identity|kv-pcie-link|pcieNameSuffix|pciePill|@\s*PCIe/);
  }
  assert.doesNotMatch(source, /kv-gpu-identity|kv-pcie-link|pcieNameSuffix|@\s*PCIe/);
  assert.doesNotMatch(source, /dashboard-vram-separator/);
  assert.match(source, /pciePillModel\(/);
  assert.equal((source.match(/pciePill\(pcieLinkLookupForIdentity\(/g) ?? []).length, 2,
    'both GPU card branches render the VRAM PCIe pill through the shared helper');
  assert.match(source, /'PCIe -'/);
});

test('T3 ancestor tooltip attributes the source and omits the same-source suffix', () => {
  const parent = { ...link(4, 8, 4, 16), source: 'parent', endpoint: false };
  const tooltip = pcieLinkTooltip(parent);
  assertCurrentOnlyTooltip(tooltip,
    'Current: PCIe 4.0 x8 reported by parent (ancestor link may differ from the GPU endpoint)'
    + SNAPSHOT_CAVEAT);
  assert.doesNotMatch(tooltip, /same source/);
  const endpoint = { ...link(4, 8, 4, 16), source: 'endpoint', endpoint: true };
  assert.doesNotMatch(pcieLinkTooltip(endpoint), /reported by/);
});

test('T4 Gen6 tooltip shows only the current generation and width', () => {
  const gen6 = link(6, 16, 6, 16);
  assert.equal(formatPcieLink(gen6), 'PCIe 6.0 x16');
  assertCurrentOnlyTooltip(pcieLinkTooltip(gen6),
    'Current: PCIe 6.0 x16' + SNAPSHOT_CAVEAT);
  const gen6NoMax = link(6, 8);
  assertCurrentOnlyTooltip(pcieLinkTooltip(gen6NoMax),
    'Current: PCIe 6.0 x8' + SNAPSHOT_CAVEAT);
  const gen6Parent = { ...link(6, 8, 6, 16), source: 'parent', endpoint: false };
  assertCurrentOnlyTooltip(pcieLinkTooltip(gen6Parent),
    'Current: PCIe 6.0 x8 reported by parent (ancestor link may differ from the GPU endpoint)'
    + SNAPSHOT_CAVEAT);
});

test('lookup reasons distinguish join failure from missing or invalid link data', () => {
  const pnp = 'PCI\\VEN_8086&DEV_E20B';
  const device = { osController: { pnpDeviceId: pnp } };
  assert.equal(pcieLinkLookupForIdentity(device, []).reason, 'no-controller');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, null), controller('b', pnp, null)]).reason, 'ambiguous');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, null)]).reason, 'no-link');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, link(null, null, 4, 16))]).reason, 'max-only');
  assertCurrentOnlyTooltip(pcieUnknownText('max-only'), 'The current PCIe link was not reported for this GPU.');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, { ...link(1, 1, 1, 1), reason: 'uncorroborated-gen1x1' })]).reason, 'unconfirmed-gen1x1');
  assert.equal(pcieLinkLookupForIdentity(device, [controller('a', pnp, { ...link(4, 8, 4, 16), reason: 'invalid-type-or-size' })]).reason, 'invalid');
  const matched = pcieLinkLookupForIdentity(device, [controller('a', pnp, link(4, 8, 4, 16))]);
  assert.equal(matched.reason, 'matched');
  assert.equal(formatPcieLink(matched.link), 'PCIe 4.0 x8');
});

test('every PCIe unknown-reason output excludes all forbidden display wording', () => {
  const expected = {
    'no-controller': 'PCIe link information is unavailable: no matching display controller was found for this GPU.',
    ambiguous: 'PCIe link information is ambiguous: more than one display controller matches this GPU.',
    'no-link': 'The system did not report a usable PCIe link for this GPU.',
    'max-only': 'The current PCIe link was not reported for this GPU.',
    'unconfirmed-gen1x1': 'The reported PCIe link is an unconfirmed Gen1 x1 and was not shown.',
    invalid: 'The reported PCIe link values were invalid and were not shown.',
    matched: 'The system did not report a usable PCIe link for this GPU.',
  };
  for (const [reason, text] of Object.entries(expected)) {
    assertCurrentOnlyTooltip(pcieUnknownText(reason), text, reason);
  }
});

test('pnp aliases match case-insensitively including the pnp: prefix form', () => {
  const controllers = [controller('gpu', 'pci\\ven_8086&dev_e20b', link(4, 8, 4, 16))];
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { deviceKeys: ['pnp:PCI\\VEN_8086&DEV_E20B'] }, controllers)), 'PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { deviceKeys: ['pnp:pci\\ven_8086&dev_e20b'] }, controllers)), 'PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(
    { osController: { pnpDeviceId: 'Pnp:PCI\\Ven_8086&Dev_E20B' } }, controllers)), 'PCIe 4.0 x8');
});

test('two identical models never exchange their links, in either order', () => {
  const pnpA = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_0001';
  const pnpB = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_0002';
  const controllers = [controller('same', pnpA, link(4, 8, 4, 16)), controller('same', pnpB, link(3, 16, 4, 16))];
  const deviceA = { osController: { pnpDeviceId: pnpA } };
  const deviceB = { osController: { pnpDeviceId: pnpB } };
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceA, controllers)), 'PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceB, controllers)), 'PCIe 3.0 x16');
  const reversed = [...controllers].reverse();
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceA, reversed)), 'PCIe 4.0 x8');
  assert.equal(formatPcieLink(pcieLinkForIdentity(deviceB, reversed)), 'PCIe 3.0 x16');
});

test('the VRAM PCIe pill uses exact fuchsia tokens, capsule geometry and wrap rules', () => {
  const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
  assert.doesNotMatch(css, /\.kv-pcie-link/);
  assert.doesNotMatch(css, /\.kv-gpu-identity/);
  assert.doesNotMatch(css, /\.dashboard-vram-separator/);
  assert.doesNotMatch(css, /@\s*PCIe/);
  const freqRule = css.match(/\.kv-live-freq,\s*\.kv-static-freq\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(freqRule, /font-family:\s*var\(--mono\)/);
  assert.match(freqRule, /color:\s*var\(--accent\)/);
  assert.match(freqRule, /font-weight:\s*650/);
  assert.doesNotMatch(freqRule, /kv-pcie-link|rebar-pill|status-ok|status-error|background/);
  const root = css.match(/:root\s*\{([\s\S]*?)\n\}/)?.[1] ?? '';
  assert.match(root, /--pcie-link-fg:\s*#E879F9;/);
  assert.match(root, /--pcie-link-bg:\s*color-mix\(in srgb, #E879F9 12%, transparent\);/);
  assert.match(root, /--pcie-link-border:\s*color-mix\(in srgb, #E879F9 45%, var\(--border\)\);/);
  const light = css.match(/\[data-theme="light"\]\s*\{([\s\S]*?)\n\}/)?.[1] ?? '';
  assert.match(light, /--pcie-link-fg:\s*#A21CAF;/);
  assert.match(light, /--pcie-link-bg:\s*color-mix\(in srgb, #A21CAF 10%, transparent\);/);
  assert.match(light, /--pcie-link-border:\s*color-mix\(in srgb, #A21CAF 45%, var\(--border\)\);/);
  const pill = css.match(/\.pcie-pill\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(pill, /display:\s*inline-flex/i);
  assert.match(pill, /align-items:\s*center/i);
  assert.match(pill, /white-space:\s*nowrap/i);
  assert.match(pill, /min-height:\s*20px/i);
  assert.match(pill, /padding:\s*2px 7px/i);
  assert.match(pill, /border:\s*1px solid transparent/i);
  assert.match(pill, /border-radius:\s*var\(--radius-pill\)/i);
  assert.match(pill, /font:\s*650 11px\/1\.2 var\(--font\)/i);
  assert.match(pill, /letter-spacing:\s*\.01em/i);
  assert.match(pill, /box-shadow:\s*none/i);
  assert.doesNotMatch(pill, /transition|glow|:hover/i);
  const known = css.match(/\.pcie-pill\.status-known\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(known, /color:\s*var\(--pcie-link-fg\)/);
  assert.match(known, /border-color:\s*var\(--pcie-link-border\)/);
  assert.match(known, /background:\s*var\(--pcie-link-bg\)/);
  const unknown = css.match(/\.pcie-pill\.status-unknown\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(unknown, /color:\s*var\(--text-muted\)/);
  assert.match(unknown, /border:\s*1px dashed var\(--border-strong\)/);
  assert.match(unknown, /background:\s*var\(--bg-inset\)/);
  const compact = css.match(/\.dashboard-supporting-grid \.pcie-pill\s*\{[^}]*\}/)?.[0] ?? '';
  assert.match(compact, /min-height:\s*18px/i);
  assert.match(compact, /padding:\s*2px 6px/i);
  assert.match(compact, /font-size:\s*10px/i);
  assert.match(css, /\.dashboard-vram-value \{[^}]*flex-wrap:\s*wrap;[^}]*row-gap:\s*4px;/);
  assert.match(css, /\.dashboard-supporting-grid \.dashboard-vram-value \{ flex-wrap: wrap; row-gap: 4px; \}/);
  assert.match(css, /\.dashboard-supporting-grid \.dashboard-vram-value \{ gap: 6px; row-gap: 4px; \}/);
  assert.doesNotMatch(css, /\.dashboard-vram-value \{[^}]*nowrap/);
  const capsule = css.match(/#app :is\(([\s\S]*?)\) \{ border-radius: var\(--radius-pill\); \}/)?.[0] ?? '';
  assert.match(capsule, /\.pcie-pill/);
  assert.doesNotMatch(css, /\.pcie-pill[^{]*:(?:hover|focus|active)/);
  assert.doesNotMatch(css, /\.pcie-pill[^{]*\{[^}]*transition/);
});

test('shared canonical/legacy controller shapes resolve through the real lookup', () => {
  const fixture = JSON.parse(readFileSync(new URL('../../../src-tauri/src/backend/fixtures/pcie-controller-shapes.json', import.meta.url), 'utf8'));
  assert.ok(fixture.cases.length >= 9, 'shared fixture carries the canonical and legacy cases');
  assert.doesNotMatch(JSON.stringify(fixture), /@\s*PCIe/);
  const formats = Object.fromEntries(fixture.cases.map((entry) => [entry.name, entry.expected.format]));
  assert.equal(formats['valid-link'], 'PCIe 4.0 x8');
  assert.equal(formats['ancestor-link'], 'PCIe 4.0 x8');
  for (const entry of fixture.cases) {
    const lookup = pcieLinkLookupForIdentity(entry.device, [entry.controller]);
    assert.equal(lookup.reason, entry.expected.reason, entry.name);
    assert.deepEqual(lookup.link, entry.expected.link, entry.name);
    assert.equal(formatPcieLink(lookup.link), entry.expected.format, entry.name);
    if (entry.expected.tooltip) assertCurrentOnlyTooltip(pcieLinkTooltip(lookup.link), entry.expected.tooltip, entry.name);
    if (entry.expected.tooltipFragment) assert.ok(pcieLinkTooltip(lookup.link)?.includes(entry.expected.tooltipFragment), entry.name);
    if (entry.expected.unknownFragment) assert.ok(pcieUnknownText(lookup.reason).includes(entry.expected.unknownFragment), entry.name);
    console.log('[preview] ' + entry.name + ' -> ' + lookup.reason + ' | ' + (formatPcieLink(lookup.link) ?? pcieUnknownText(lookup.reason)));
  }
});

test('driver request eligibility: discrete Intel with deviceKey, PNP and nonzero BDF', () => {
  const device = {
    deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
    deviceKeys: ['pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000'],
    pciVendorId: '0x00008086',
    pciDeviceId: '0x0000e20b',
    bdf: { bus: 3, device: 0, function: 0 },
    driverVersion: '32.0.140.4109',
    integrated: false,
    mobile: false,
    osController: null,
  };
  assert.equal(pcieDriverEligible(device), true);
  assert.deepEqual(pcieDriverRequestForDevice(device, 1), {
    v: 1,
    deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
    pnpDeviceId: 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000',
    bdf: { domain: null, bus: 3, device: 0, function: 0 },
    vendorId: 0x8086,
    deviceId: 0xe20b,
    driverVersion: '32.0.140.4109',
    generation: 1,
  });
  const withDomain = pcieDriverRequestForDevice({ ...device, bdf: { domain: 2, bus: 3, device: 0, function: 0 } }, 1);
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
    assert.equal(pcieDriverEligible(bad), false, name);
  }
  assert.equal(pcieDriverRequestForDevice(device, 0), null, 'generation starts at 1');
  // Case/whitespace variants of one PNP alias are one identity, not ambiguity.
  const aliased = pcieDriverRequestForDevice({
    ...device,
    deviceKeys: ['pnp:pci\\ven_8086&dev_e20b&subsys_00000000', 'pnp: PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000 '],
  }, 1);
  assert.equal(aliased.pnpDeviceId, 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000');
  assert.deepEqual(Object.keys(aliased).sort(),
    ['bdf', 'deviceId', 'deviceKey', 'driverVersion', 'generation', 'pnpDeviceId', 'v', 'vendorId']);
});

const driverDevice = {
  deviceKey: 'pci:0x00008086:0x0000e20b@3:0.0',
  deviceKeys: ['pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000'],
  pciVendorId: '0x00008086',
  pciDeviceId: '0x0000e20b',
  bdf: { bus: 3, device: 0, function: 0 },
  driverVersion: '32.0.140.4109',
};
const driverRequest = pcieDriverRequestForDevice(driverDevice, 1);
const driverReply = (overrides = {}) => ({
  v: 1,
  kind: 'status',
  target: {
    deviceKey: driverRequest.deviceKey,
    bdf: { domain: null, bus: 3, device: 0, function: 0 },
    driverVersion: driverRequest.driverVersion,
    generation: 1,
  },
  current: { gen: 3, width: 8 },
  max: { gen: 4, width: 8 },
  status: 'unknown',
  reason: null,
  source: 'sysman',
  snapshot: true,
  capturedAt: 1700000000000,
  ...overrides,
});

test('driver status reply with current 3x8 formats pill text and honest tooltip', () => {
  const normalized = normalizePcieDriverReply(driverReply(), driverRequest);
  assert.ok(normalized, 'kind status + current is accepted');
  assert.deepEqual(normalized.current, { gen: 3, width: 8 });
  assert.deepEqual(normalized.max, { gen: 4, width: 8 });
  const link = pcieDriverLinkFromReply(normalized);
  assert.equal(formatPcieDriverLink(link), 'PCIe 3.0 x8');
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(link),
    'Intel driver reports PCIe 3.0 x8 (link status: unknown). One-shot snapshot. It is not polled live.');
  assert.doesNotMatch(formatPcieDriverLink(link), /x4|maximum|capability/i, 'the maximum is never inline');
  // Gen6 driver current uses the same generation/width grammar.
  const gen6 = pcieDriverLinkFromReply(normalizePcieDriverReply(driverReply({
    current: { gen: 6, width: 16 }, max: { gen: 6, width: 16 },
  }), driverRequest));
  assert.equal(formatPcieDriverLink(gen6), 'PCIe 6.0 x16');
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(gen6),
    'Intel driver reports PCIe 6.0 x16 (link status: unknown). One-shot snapshot. It is not polled live.');
  // an ok/good reply uses the same inline grammar with its status stated.
  const ok = pcieDriverLinkFromReply(normalizePcieDriverReply(driverReply({
    kind: 'ok', status: 'good', current: { gen: 4, width: 8 }, max: { gen: 4, width: 16 },
  }), driverRequest));
  assert.equal(formatPcieDriverLink(ok), 'PCIe 4.0 x8');
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(ok),
    'Intel driver reports PCIe 4.0 x8 (link status: good). One-shot snapshot. It is not polled live.');
  // a mock source is labelled as mock.
  const mock = pcieDriverLinkFromReply(normalizePcieDriverReply(driverReply({ source: 'mock' }), driverRequest));
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(mock),
    'Mock Intel driver reports PCIe 3.0 x8 (link status: unknown). One-shot snapshot. It is not polled live.');
  // status labels map honestly.
  const issues = pcieDriverLinkFromReply(normalizePcieDriverReply(driverReply({ status: 'stability-issues' }), driverRequest));
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(issues),
    'Intel driver reports PCIe 3.0 x8 (link status: stability issues). One-shot snapshot. It is not polled live.');
  const quality = pcieDriverLinkFromReply(normalizePcieDriverReply(driverReply({ status: 'quality-issues' }), driverRequest));
  assertCurrentOnlyTooltip(pcieDriverLinkTooltip(quality),
    'Intel driver reports PCIe 3.0 x8 (link status: quality issues). One-shot snapshot. It is not polled live.');
});

test('driver reply without current stays unknown; untrusted replies fail closed', () => {
  const noCurrent = normalizePcieDriverReply(driverReply({ current: null }), driverRequest);
  assert.ok(noCurrent, 'a status reply without current still normalizes');
  assert.equal(pcieDriverLinkFromReply(noCurrent), null);
  assert.equal(formatPcieDriverLink(null), null);
  assert.equal(pcieDriverLinkTooltip(null), null);
  for (const [name, bad] of [
    ['invalid current gen', driverReply({ current: { gen: 7, width: 8 } })],
    ['invalid current width', driverReply({ current: { gen: 4, width: 3 } })],
    ['ok with non-good status', driverReply({ kind: 'ok' })],
    ['status with good status', driverReply({ status: 'good' })],
    ['status still running', driverReply({ stillRunning: true })],
    ['wrong device key', driverReply({ target: { ...driverReply().target, deviceKey: 'other' } })],
    ['wrong generation', driverReply({ target: { ...driverReply().target, generation: 2 } })],
    ['wrong driver version', driverReply({ target: { ...driverReply().target, driverVersion: 'other' } })],
    ['wrong BDF', driverReply({ target: { ...driverReply().target, bdf: { domain: null, bus: 4, device: 0, function: 0 } } })],
    ['bad source', driverReply({ source: 'electron' })],
    ['not a snapshot', driverReply({ snapshot: false })],
    ['bad capturedAt', driverReply({ capturedAt: null })],
  ]) {
    assert.equal(normalizePcieDriverReply(bad, driverRequest), null, name);
  }
  // A malformed maximum is dropped, never substituted for current.
  const badMax = normalizePcieDriverReply(driverReply({ max: { gen: 7, width: 8 } }), driverRequest);
  assert.deepEqual(badMax.current, { gen: 3, width: 8 });
  assert.equal(badMax.max, null);
  // A maximum below current is dropped.
  const lowerMax = normalizePcieDriverReply(driverReply({ max: { gen: 3, width: 4 } }), driverRequest);
  assert.equal(lowerMax.max, null);
  // Uncorroborated Gen1 x1 current never displays a link.
  const gen1x1 = normalizePcieDriverReply(driverReply({ current: { gen: 1, width: 1 }, max: null }), driverRequest);
  assert.ok(gen1x1);
  assert.equal(pcieDriverLinkFromReply(gen1x1), null);
  // Unsupported/error replies normalize but carry no link.
  const unsupported = normalizePcieDriverReply(driverReply({
    kind: 'unsupported', current: null, max: null, status: null, reason: 'missing-symbol',
  }), driverRequest);
  assert.ok(unsupported);
  assert.equal(pcieDriverLinkFromReply(unsupported), null);
});

test('link-error status rejects current and maximum during normalization', () => {
  for (const reply of [
    driverReply({ status: 'link-error' }),
    driverReply({ status: 'link-error', current: null }),
  ]) {
    assert.equal(normalizePcieDriverReply(reply, driverRequest), null);
  }
  const observation = normalizePcieDriverReply(driverReply({
    status: 'link-error', current: null, max: null,
  }), driverRequest);
  assert.ok(observation, 'a link-error observation without link values remains valid');
  assert.equal(observation.current, null);
  assert.equal(observation.max, null);
  assert.equal(pcieDriverLinkFromReply(observation), null);
});

test('link-error cannot extract or render a driver current link', () => {
  const reply = driverReply({ status: 'link-error' });
  assert.equal(pcieDriverLinkFromReply(reply), null);
  const link = {
    kind: 'status', status: 'link-error', current: { gen: 3, width: 8 },
    max: { gen: 4, width: 8 }, source: 'sysman',
  };
  assert.equal(formatPcieDriverLink(link), null);
  assert.equal(pcieDriverLinkTooltip(link), null);
});

test('the pcie:check-link channel is declared and called once per session from the Dashboard', () => {
  const root = new URL('../../../', import.meta.url);
  const contract = JSON.parse(readFileSync(new URL('src-tauri/generated/bridge-contract.json', root), 'utf8'));
  assert.ok(contract.invokeChannels.includes('pcie:check-link'), 'channel stays declared in invokeChannels');
  assert.ok(contract.roleChannels.main.includes('pcie:check-link'), 'channel stays declared for role main');
  assert.equal(contract.invokeChannels.length, 188, 'contract keeps 188 invokes');
  assert.equal(contract.roleEvents.main.length, 23, 'contract keeps 23 main events');
  const preload = readFileSync(new URL('src/preload.cjs', root), 'utf8');
  assert.match(preload, /pcieCheckLink: \(request\) => ipcRenderer\.invoke\('pcie:check-link', request\)/);
  const dashboard = readFileSync(new URL('src/renderer/pages/dashboard.ts', root), 'utf8');
  const styles = readFileSync(new URL('src/renderer/styles.css', root), 'utf8');
  assert.doesNotMatch(dashboard, /pcie-check|PCIE_CHECK|Check PCIe link|Dismiss PCIe link result/);
  assert.doesNotMatch(styles, /pcie-check/);
  assert.match(dashboard, /function pciePillModel\(/);
  assert.match(dashboard, /function pciePill\(/);
  assert.match(dashboard, /function refreshPcieDriverPill\(/);
  assert.equal((dashboard.match(/pciePill\(pcieLinkLookupForIdentity\(/g) ?? []).length, 2,
    'both GPU card branches render the VRAM PCIe pill through the shared helper');
  assert.match(dashboard, /\.kv\[data-label="VRAM"\] \.dashboard-vram-value/);
  assert.match(dashboard, /\.pcie-pill/);
  assert.match(dashboard, /'PCIe -'/);
  assert.doesNotMatch(dashboard, /@\s*PCIe|kv-pcie-link|kv-gpu-identity|pcieNameSuffix|dashboard-vram-separator/);
  assert.doesNotMatch(styles, /@\s*PCIe|kv-pcie-link|kv-gpu-identity|dashboard-vram-separator/);
  assert.match(styles, /\.pcie-pill\s*\{/);
  const modelStart = dashboard.indexOf('function pciePillModel(');
  const modelEnd = dashboard.indexOf('function pciePill(');
  assert.ok(modelStart >= 0 && modelEnd > modelStart, 'shared pill model helper exists');
  const model = dashboard.slice(modelStart, modelEnd);
  assert.ok(model.indexOf('formatPcieLink(lookup.link)') >= 0, 'OS snapshot is evaluated first');
  assert.ok(model.indexOf('formatPcieLink(lookup.link)') < model.indexOf('formatPcieDriverLink('),
    'validated OS snapshot wins over the one-shot driver reply');
  assert.ok(model.indexOf('formatPcieDriverLink(') < model.indexOf('pcieUnknownText('),
    'unknown is the final fallback');
  assert.match(model, /return integrated \? null : \{ state: 'unknown', text: 'PCIe -', tooltip: pcieUnknownText\(lookup\.reason\) \};/);
  // One automatic one-shot call site, gated by a module-level session flag.
  assert.match(dashboard, /const pcieDriverSession/);
  assert.match(dashboard, /pcieDriverSession\.attempted/);
  assert.equal((dashboard.match(/api\.pcieCheckLink\(/g) ?? []).length, 1, 'exactly one call site');
  assert.match(dashboard, /pcieDriverEligible\(device\)/);
  assert.match(dashboard, /formatPcieDriverLink\(/);
  assert.match(dashboard, /pcieDriverLinkTooltip\(/);
  assert.doesNotMatch(dashboard, /setInterval\([^)]*pcie|pcie[^\n]*setInterval\(/i, 'no polling timer');
  const build = readFileSync(new URL('scripts/build-tauri-frontend.mjs', root), 'utf8');
  assert.match(build, /invokeChannels\.length !== 188 \|\| eventChannels\.length !== 23/);
  // The old check UI model, its tests and its reply fixture are gone.
  assert.equal(existsSync(new URL('src/renderer/pure/pcie-check.ts', root)), false);
  assert.equal(existsSync(new URL('src/renderer/pure/pcie-check.test.js', root)), false);
  assert.equal(existsSync(new URL('src-tauri/src/backend/fixtures/pcie-check-replies.json', root)), false);
});

