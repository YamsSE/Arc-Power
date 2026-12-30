import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// --- minimal fake DOM (same shape as the intel dialog test) ----------------
class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this._textContent = '';
    this.className = '';
    this.dataset = {};
    this.style = {};
    this.parentNode = null;
  }
  set textContent(value) {
    this._textContent = String(value);
    for (const child of this.children) child.parentNode = null;
    this.children = [];
  }
  get textContent() {
    return this._textContent + this.children.map((child) => child.textContent ?? String(child)).join('');
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attributes, name) ? this.attributes[name] : null; }
  removeAttribute(name) { delete this.attributes[name]; }
  addEventListener(name, listener) {
    const list = this.listeners.get(name) ?? [];
    list.push(listener);
    this.listeners.set(name, list);
  }
  removeEventListener(name, listener) {
    const list = this.listeners.get(name) ?? [];
    this.listeners.set(name, list.filter((item) => item !== listener));
  }
  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._textContent += node; continue; }
      if (!node) continue;
      if (node.parentNode) {
        const index = node.parentNode.children.indexOf(node);
        if (index >= 0) node.parentNode.children.splice(index, 1);
      }
      this.children.push(node);
      node.parentNode = this;
    }
  }
  replaceChildren(...nodes) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this._textContent = '';
    this.append(...nodes);
  }
  contains(node) {
    return this === node || this.children.some((child) => child.contains(node));
  }
  click() {
    for (const listener of [...(this.listeners.get('click') ?? [])]) {
      listener({ target: this, currentTarget: this, preventDefault() {} });
    }
  }
}

function find(node, predicate) {
  if (!node || typeof node !== 'object') return null;
  if (predicate(node)) return node;
  for (const child of node.children ?? []) {
    const match = find(child, predicate);
    if (match) return match;
  }
  return null;
}

const body = new FakeElement('body');
const documentMock = {
  body,
  visibilityState: 'visible',
  hidden: false,
  createElement: (tagName) => new FakeElement(tagName),
  createElementNS: (_namespace, tagName) => new FakeElement(tagName),
  getElementById: (id) => body.children.find((child) => child.attributes.id === id) ?? null,
  addEventListener: () => {},
  removeEventListener: () => {},
};
const windowMock = {
  arcPower: {},
  location: { hash: '' },
  addEventListener: () => {},
  removeEventListener: () => {},
};
Object.defineProperty(globalThis, 'document', { configurable: true, value: documentMock });
Object.defineProperty(globalThis, 'window', { configurable: true, value: windowMock });

const { createDriverDownloadIndicator, driverDownloadIndicatorEntries } = await import('./driver-download-indicator.ts');

// --- fixtures ---------------------------------------------------------------
const arcRelease = {
  version: '32.0.101.9000',
  releaseDate: '2026-10-01',
  officialPageUrl: 'https://www.intel.com/unused-in-renderer',
  changelog: ['Improved Arc stability'],
  sizeBytes: 1000,
};
const installed = '32.0.101.7000';

function idleState(kind) {
  return {
    kind,
    status: 'idle',
    version: null,
    installed: null,
    release: null,
    bytesDownloaded: 0,
    totalBytes: 0,
    percent: 0,
    sizeBytes: null,
    error: null,
    startedAtMs: null,
  };
}

function snapshot(arc = {}, pro = {}) {
  return {
    arc: { ...idleState('arc'), ...arc },
    pro: { ...idleState('pro'), ...pro },
  };
}

function createHarness() {
  const calls = { dialog: [], navigate: [], notify: [] };
  let current = snapshot();
  const indicator = createDriverDownloadIndicator({
    getDownloads: () => current,
    showDialog: (...args) => { calls.dialog.push(args); },
    navigateToLibrary: (...args) => { calls.navigate.push(args); },
    notify: (...args) => { calls.notify.push(args); },
  });
  const apply = (next) => {
    current = next;
    indicator.update(next);
  };
  return { indicator, calls, apply };
}

function labelOf(node) {
  return find(node, (child) => child.className === 'driver-download-chip-label');
}
function trackOf(node) {
  return find(node, (child) => child.getAttribute('role') === 'progressbar');
}
function fillOf(node) {
  return find(node, (child) => child.className === 'driver-download-chip-fill');
}
function hasLiveRegion(root) {
  return Boolean(find(root, (node) => node.getAttribute('aria-live') !== null || node.getAttribute('aria-atomic') !== null));
}

// --- tests ------------------------------------------------------------------
test('idle and cancelled downloads render nothing and emit no visibility/toast events', () => {
  const h = createHarness();
  const visibility = [];
  h.indicator.onVisibilityChange((visible) => visibility.push(visible));

  assert.equal(h.indicator.element, null, 'no indicator before any download state');
  h.apply(snapshot());
  assert.equal(h.indicator.element, null, 'idle keeps the indicator hidden');
  h.apply(snapshot({ status: 'cancelled', version: arcRelease.version, release: arcRelease }));
  assert.equal(h.indicator.element, null, 'cancelled keeps the indicator hidden');
  assert.deepEqual(visibility, []);
  assert.equal(h.calls.notify.length, 0);
  assert.equal(h.calls.dialog.length, 0);
});

test('preparing uses indeterminate copy and downloading exposes determinate progressbar semantics', () => {
  const h = createHarness();
  h.apply(snapshot({ status: 'preparing', version: arcRelease.version, release: arcRelease, installed }));

  const root = h.indicator.element;
  assert.ok(root, 'preparing is visible');
  assert.equal(root.getAttribute('role'), 'group');
  assert.equal(root.getAttribute('aria-label'), 'Intel driver downloads');
  assert.equal(root.children.length, 1);
  const preparingButton = root.children[0];
  assert.equal(preparingButton.tagName, 'BUTTON');
  assert.ok(preparingButton.className.includes('is-preparing'));
  assert.equal(labelOf(preparingButton).textContent, 'Arc 32.0.101.9000 · Preparing...');
  assert.match(preparingButton.getAttribute('aria-label'), /^Intel Arc driver 32\.0\.101\.9000, preparing download\. Open Intel driver dialog\.$/);
  const preparingTrack = trackOf(preparingButton);
  assert.ok(preparingTrack, 'preparing has a progress track');
  assert.equal(preparingTrack.getAttribute('aria-valuemin'), '0');
  assert.equal(preparingTrack.getAttribute('aria-valuemax'), '100');
  assert.equal(preparingTrack.getAttribute('aria-valuenow'), null, 'preparing is indeterminate');
  assert.equal(preparingTrack.getAttribute('aria-valuetext'), 'Preparing download');
  assert.equal(hasLiveRegion(root), false, 'no aria-live region in the indicator');

  h.apply(snapshot({
    status: 'downloading', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 420, totalBytes: 1000, percent: 42,
  }));
  const downloadingRoot = h.indicator.element;
  assert.equal(downloadingRoot, root, 'the indicator container is stable across phase transitions');
  const button = downloadingRoot.children[0];
  assert.ok(button.className.includes('is-downloading'));
  assert.equal(labelOf(button).textContent, 'Arc 32.0.101.9000 · 42%');
  assert.match(button.getAttribute('aria-label'), /^Intel Arc driver 32\.0\.101\.9000, downloading 42%\. Open Intel driver dialog\.$/);
  const track = trackOf(button);
  assert.equal(track.getAttribute('aria-valuenow'), '42');
  assert.equal(track.getAttribute('aria-valuetext'), '42%');
  assert.equal(fillOf(button).style.width, '42%');
  assert.equal(hasLiveRegion(downloadingRoot), false, 'progress updates never add an aria-live region');
});

test('progress ticks mutate the existing chip DOM in place without duplicate listeners', () => {
  const h = createHarness();
  h.apply(snapshot({
    status: 'downloading', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 100, totalBytes: 1000, percent: 10,
  }));
  const root = h.indicator.element;
  const button = root.children[0];
  const label = labelOf(button);
  const track = trackOf(button);
  const fill = fillOf(button);
  assert.equal(button.listeners.get('click').length, 1);

  h.apply(snapshot({
    status: 'downloading', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 550, totalBytes: 1000, percent: 55,
  }));
  h.apply(snapshot({
    status: 'downloading', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 800, totalBytes: 1000, percent: 80,
  }));

  assert.equal(h.indicator.element, root);
  assert.equal(root.children[0], button, 'progress updates never rebuild the chip');
  assert.equal(labelOf(button), label, 'label node is mutated in place');
  assert.equal(trackOf(button), track, 'progressbar node is mutated in place');
  assert.equal(fillOf(button), fill, 'fill node is mutated in place');
  assert.equal(label.textContent, 'Arc 32.0.101.9000 · 80%');
  assert.equal(track.getAttribute('aria-valuenow'), '80');
  assert.equal(fill.style.width, '80%');
  assert.equal(button.listeners.get('click').length, 1, 'no listener added on progress ticks');

  // A GpuHeader re-render detaches and re-attaches the same indicator node.
  const headerHost = new FakeElement('div');
  headerHost.replaceChildren(root);
  headerHost.replaceChildren(root);
  assert.equal(button.listeners.get('click').length, 1, 're-attaching never duplicates listeners');
  button.click();
  assert.equal(h.calls.dialog.length, 1, 'one click opens exactly one dialog');
});

test('ready and error states show success/danger copy and seed the dialog from controller state', () => {
  const h = createHarness();
  h.apply(snapshot({
    status: 'ready', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 1000, totalBytes: 1000, percent: 100, sizeBytes: 1000,
  }));
  let root = h.indicator.element;
  let button = root.children[0];
  assert.ok(button.className.includes('is-ready'));
  assert.equal(labelOf(button).textContent, 'Intel driver ready to install');
  assert.match(button.getAttribute('aria-label'), /^Intel Arc driver 32\.0\.101\.9000, ready to install\. Open Intel driver dialog\.$/);
  assert.equal(trackOf(button), null, 'ready state has no progress track');
  assert.equal(h.calls.notify.length, 1, 'ready transition emits one toast');
  button.click();
  assert.equal(h.calls.dialog.length, 1);
  assert.equal(h.calls.dialog[0][0], 'arc');
  assert.equal(h.calls.dialog[0][1], installed);
  assert.equal(h.calls.dialog[0][2], arcRelease);
  assert.equal(h.calls.dialog[0][3], true, 'ready state seeds initiallyDownloaded');

  h.apply(snapshot({
    status: 'error', version: arcRelease.version, release: arcRelease, installed,
    error: 'Network unavailable.',
  }));
  root = h.indicator.element;
  button = root.children[0];
  assert.ok(button.className.includes('is-error'));
  assert.equal(labelOf(button).textContent, 'Intel driver download failed');
  assert.match(button.getAttribute('aria-label'), /^Intel Arc driver 32\.0\.101\.9000, download failed\. Open Intel driver dialog\.$/);
  assert.match(button.getAttribute('title'), /Network unavailable\./);
  assert.equal(trackOf(button), null, 'error state has no progress track');
  button.click();
  assert.equal(h.calls.dialog.length, 2);
  assert.equal(h.calls.dialog[1][3], false, 'error state opens the dialog idle for retry');
});

test('two kinds render arc then pro and fall back to Driver Library without release metadata', () => {
  const h = createHarness();
  const proVersion = '32.0.101.9100';
  h.apply(snapshot(
    { status: 'downloading', version: arcRelease.version, release: null, installed: null, bytesDownloaded: 25, totalBytes: 100, percent: 25 },
    { status: 'preparing', version: proVersion, release: null, installed: null },
  ));
  const root = h.indicator.element;
  assert.equal(root.children.length, 2);
  assert.equal(root.children[0].dataset.kind, 'arc');
  assert.equal(root.children[1].dataset.kind, 'pro');
  assert.equal(labelOf(root.children[0]).textContent, 'Arc 32.0.101.9000 · 25%');
  assert.equal(labelOf(root.children[1]).textContent, `Arc Pro ${proVersion} · Preparing...`);
  assert.match(root.children[1].getAttribute('aria-label'), /^Intel Arc Pro driver 32\.0\.101\.9100, preparing download\. Open Driver Library\.$/);

  assert.deepEqual(driverDownloadIndicatorEntries(snapshot(
    { status: 'ready', version: arcRelease.version },
    { status: 'downloading', version: proVersion },
  )).map((entry) => entry.kind), ['arc', 'pro']);

  root.children[0].click();
  assert.deepEqual(h.calls.navigate, [['arc', arcRelease.version]], 'missing metadata falls back to Driver Library');
  assert.equal(h.calls.dialog.length, 0);

  const firstButton = root.children[0];
  h.apply(snapshot(
    { status: 'downloading', version: arcRelease.version, release: null, bytesDownloaded: 60, totalBytes: 100, percent: 60 },
    { status: 'preparing', version: proVersion, release: null },
  ));
  assert.equal(root.children[0], firstButton, 'two-kind progress tick stays in place');
  assert.equal(labelOf(firstButton).textContent, 'Arc 32.0.101.9000 · 60%');
});

test('completion and failure toasts fire once per transition and actions open dialog or library', () => {
  const h = createHarness();
  const downloading = snapshot({ status: 'downloading', version: arcRelease.version, release: arcRelease, percent: 50 });
  h.apply(downloading);
  assert.equal(h.calls.notify.length, 0, 'active progress never toasts');

  const ready = snapshot({
    status: 'ready', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 1000, totalBytes: 1000, percent: 100,
  });
  h.apply(ready);
  assert.equal(h.calls.notify.length, 1);
  const [readyKind, readyTitle, readyMessage, readyAction] = h.calls.notify[0];
  assert.equal(readyKind, 'success');
  assert.equal(readyTitle, 'Intel driver ready to install');
  assert.match(readyMessage, /Arc driver 32\.0\.101\.9000 is downloaded and verified\./);
  assert.equal(readyAction.label, 'Install');

  // Repeated snapshots / refresh (header re-render proxies) never duplicate.
  h.apply(snapshot({
    status: 'ready', version: arcRelease.version, release: arcRelease, installed,
    bytesDownloaded: 1000, totalBytes: 1000, percent: 100,
  }));
  h.indicator.refresh();
  h.indicator.refresh();
  assert.equal(h.calls.notify.length, 1, 'ready toast is emitted once');

  readyAction.run();
  assert.equal(h.calls.dialog.length, 1, 'ready toast action opens the dialog');
  assert.equal(h.calls.dialog[0][0], 'arc');

  const failed = snapshot({ status: 'error', version: arcRelease.version, release: arcRelease, installed, error: 'disk full' });
  h.apply(failed);
  assert.equal(h.calls.notify.length, 2);
  const [errorKind, errorTitle, errorMessage, errorAction] = h.calls.notify[1];
  assert.equal(errorKind, 'error');
  assert.equal(errorTitle, 'Intel driver download failed');
  assert.match(errorMessage, /disk full/);
  assert.equal(errorAction.label, 'Retry');
  h.apply(snapshot({ status: 'error', version: arcRelease.version, release: arcRelease, installed, error: 'disk full' }));
  assert.equal(h.calls.notify.length, 2, 'the same failure does not toast twice');
  errorAction.run();
  assert.equal(h.calls.dialog.length, 2, 'failure toast action opens the dialog');

  // Retry (active) then a new failure is a fresh transition and toasts again.
  h.apply(snapshot({ status: 'preparing', version: arcRelease.version, release: arcRelease, installed }));
  h.apply(snapshot({ status: 'error', version: arcRelease.version, release: arcRelease, installed, error: 'disk full' }));
  assert.equal(h.calls.notify.length, 3);

  // Toast action falls back to the library when metadata is missing.
  const orphanVersion = '32.0.101.9999';
  h.apply(snapshot({ status: 'ready', version: orphanVersion, release: null, installed: null }));
  assert.equal(h.calls.notify.length, 4);
  const fallbackToast = h.calls.notify[3];
  fallbackToast[3].run();
  assert.deepEqual(h.calls.navigate, [['arc', orphanVersion]]);
});

test('visibility notifications fire only when the indicator toggles between hidden and visible', () => {
  const h = createHarness();
  const visibility = [];
  const off = h.indicator.onVisibilityChange((visible) => visibility.push(visible));
  h.apply(snapshot());
  assert.deepEqual(visibility, []);
  h.apply(snapshot({ status: 'preparing', version: arcRelease.version }));
  assert.deepEqual(visibility, [true]);
  h.apply(snapshot({ status: 'downloading', version: arcRelease.version, percent: 10 }));
  h.apply(snapshot({ status: 'ready', version: arcRelease.version, release: arcRelease }));
  assert.deepEqual(visibility, [true], 'phase changes inside a visible indicator do not re-render the header');
  h.apply(snapshot());
  assert.deepEqual(visibility, [true, false]);
  off();
  h.apply(snapshot({ status: 'preparing', version: arcRelease.version }));
  assert.deepEqual(visibility, [true, false], 'unsubscribed listener receives no updates');
});

test('header mount, app boot wiring and token-only styles are pinned', () => {
  const header = readFileSync(new URL('./header.ts', import.meta.url), 'utf8');
  assert.match(header, /downloadIndicator\?: DriverDownloadIndicator/);
  assert.match(header, /this\.downloadIndicator\?\.onVisibilityChange\(\(\) => \{ this\.render\(\); \}\)/);
  assert.match(header, /const downloadIndicator = this\.downloadIndicator\?\.element \?\? null;/);
  assert.match(header, /const status = \[downloadIndicator, fsSelect, mockBadge\]/);
  assert.match(header, /if \(!identity && status\.length === 0\)/);

  const app = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  assert.match(app, /import \{ driverDownloadIndicator \} from '\.\/components\/driver-download-indicator\.ts';/);
  assert.match(app, /import \{ getDriverDownloads, initDriverDownloads, subscribeDriverDownloads \} from '\.\/driver-downloads\.ts';/);
  assert.match(app, /downloadIndicator: driverDownloadIndicator,/);
  assert.match(app, /initDriverDownloads\(\);\s*\n\s*driverDownloadIndicator\.update\(getDriverDownloads\(\)\);\s*\n\s*subscribeDriverDownloads\(\(downloads\) => driverDownloadIndicator\.update\(downloads\)\);/);

  const styles = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
  assert.match(styles, /#gpu-header:not\(:has\(\.gpu-status\)\) \{ display: none; \}/);
  const start = styles.indexOf('/* Intel driver download shell indicator (Slice 3).');
  const end = styles.indexOf('/* --- Intel driver download indicator: end --- */');
  assert.ok(start >= 0 && end > start, 'indicator style block exists');
  const block = styles.slice(start, end);
  assert.doesNotMatch(block, /#[0-9a-fA-F]{3,8}\b/, 'indicator styles use theme tokens only');
  assert.match(block, /\.driver-download-chip:focus-visible\s*\{[^}]*outline:\s*2px solid var\(--accent\)/);
  assert.match(block, /\.driver-download-chip\.is-ready\s*\{[^}]*var\(--success\)/);
  assert.match(block, /\.driver-download-chip\.is-error\s*\{[^}]*var\(--error\)/);
  assert.match(block, /\.driver-download-chip-label\s*\{[^}]*text-overflow:\s*ellipsis/);
  assert.match(block, /\.driver-download-chip-track\s*\{[^}]*height:\s*3px/);
  assert.match(block, /@media \(max-width: 760px\)\s*\{[\s\S]*?\.driver-download-chip\s*\{[^}]*max-width/);
  assert.match(block, /@media \(prefers-reduced-motion: reduce\)\s*\{[\s\S]*?animation:\s*none/);
});
