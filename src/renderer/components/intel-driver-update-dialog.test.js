import test from 'node:test';
import assert from 'node:assert/strict';

class FakeElement {
  constructor(tagName) {
    this.tagName = tagName.toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this._textContent = '';
    this.disabled = false;
    this.checked = false;
    this.value = 0;
    this.className = '';
    this.parentNode = null;
    this.dataset = {};
    this.hidden = false;
    this.classList = {
      toggle: (name, force) => {
        const classes = new Set(this.className.split(/\s+/).filter(Boolean));
        if (force) classes.add(name);
        else classes.delete(name);
        this.className = [...classes].join(' ');
      },
    };
  }
  set textContent(value) {
    this._textContent = String(value);
    this.children = [];
  }
  get textContent() { return this._textContent + this.children.map((child) => child.textContent ?? String(child)).join(''); }
  setAttribute(name, value) {
    this.attributes[name] = value;
    if (name === 'disabled') this.disabled = true;
    if (name === 'hidden') this.hidden = true;
  }
  addEventListener(name, listener) {
    const listeners = this.listeners.get(name) ?? [];
    listeners.push(listener);
    this.listeners.set(name, listeners);
  }
  append(...children) {
    this.children.push(...children);
    for (const child of children) if (typeof child === 'object') child.parentNode = this;
  }
  replaceChildren(...children) {
    for (const child of this.children) child.parentNode = null;
    this.children = children;
    for (const child of children) if (typeof child === 'object') child.parentNode = this;
  }
  contains(node) {
    return this === node || this.children.some((child) => child === node || child?.contains?.(node));
  }
  focus() { this.focusCount = (this.focusCount ?? 0) + 1; }
  async click() {
    if (this.disabled) return;
    for (const listener of this.listeners.get('click') ?? []) {
      await listener({ target: this, currentTarget: this, preventDefault() {} });
    }
  }
  dispatch(name, properties = {}) {
    const event = {
      target: this,
      currentTarget: this,
      ...properties,
      preventDefault() { this.defaultPrevented = true; },
    };
    for (const listener of this.listeners.get(name) ?? []) listener(event);
    return event;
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

function button(root, label) {
  return find(root, (node) => node.tagName === 'BUTTON' && node.attributes.role !== 'tab' && node.textContent === label);
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

const frames = [];
globalThis.requestAnimationFrame = (callback) => { frames.push(callback); return frames.length; };
globalThis.cancelAnimationFrame = () => {};
const flushFrames = () => { while (frames.length) frames.shift()(); };

const body = new FakeElement('body');
const root = new FakeElement('div');
root.setAttribute('id', 'modal-root');
body.append(root);
const documentListeners = new Map();
const calls = { start: [], cancel: [], install: [], opened: [], status: [], active: [] };
const progressListeners = new Set();
let starts = [];
let installFails = false;
const api = {
  async intelDriverDownloadActive() {
    calls.active.push(0);
    return { downloads: [] };
  },
  async intelDriverDownloadStatus(kind, version) {
    calls.status.push([kind, version]);
    return { downloaded: false, sizeBytes: null };
  },
  intelDriverDownloadStart(kind, version, acceptedIntelLicense) {
    calls.start.push([kind, version, acceptedIntelLicense]);
    const pending = deferred();
    starts.push({ kind, version, ...pending });
    return pending.promise;
  },
  async intelDriverDownloadCancel(kind) {
    calls.cancel.push(kind);
    return { cancelled: true };
  },
  async intelDriverInstall(kind, version) {
    calls.install.push([kind, version]);
    if (installFails) throw new Error('launch failed');
    return { launched: true };
  },
  onIntelDriverDownloadProgress(listener) {
    progressListeners.add(listener);
    return () => progressListeners.delete(listener);
  },
  async openIntelDriverDownloadPage(kind) { calls.opened.push(kind); },
};
Object.defineProperty(globalThis, 'document', {
  configurable: true,
  value: {
    body,
    visibilityState: 'visible',
    hidden: false,
    createElement: (tagName) => new FakeElement(tagName),
    getElementById: (id) => body.children.find((child) => child.attributes.id === id) ?? null,
    addEventListener: (name, listener) => documentListeners.set(name, [...(documentListeners.get(name) ?? []), listener]),
    removeEventListener: () => {},
    dispatch: (name, event = {}) => {
      const payload = { preventDefault() {}, ...event };
      for (const listener of documentListeners.get(name) ?? []) listener(payload);
      return payload;
    },
  },
});
Object.defineProperty(globalThis, 'window', {
  configurable: true,
  value: {
    arcPower: api,
    addEventListener: () => {},
    removeEventListener: () => {},
  },
});

const {
  cancelDriverDownload,
  clearDriverDownload,
  getDriverDownload,
  startDriverDownload,
} = await import('../driver-downloads.ts');
const { showIntelDriverUpdateDialog } = await import('./intel-driver-update-dialog.ts');

const release = {
  version: '32.0.101.9000',
  releaseDate: '2026-10-01',
  officialPageUrl: 'https://www.intel.com/unused-in-renderer',
  changelog: ['Improved Arc stability'],
};

function emitProgress(kind, version, bytesDownloaded, totalBytes, percent) {
  for (const listener of [...progressListeners]) {
    listener({ kind, version, bytesDownloaded, totalBytes, percent });
  }
}

async function resetScenario() {
  if (getDriverDownload('arc').status === 'preparing' || getDriverDownload('arc').status === 'downloading') {
    await cancelDriverDownload('arc');
  }
  clearDriverDownload('arc');
  clearDriverDownload('pro');
  if (getDriverDownload('pro').status === 'preparing' || getDriverDownload('pro').status === 'downloading') {
    await cancelDriverDownload('pro');
    clearDriverDownload('pro');
  }
  flushFrames();
  await tick();
  for (const key of Object.keys(calls)) calls[key].length = 0;
  starts = [];
  installFails = false;
  root.replaceChildren();
}

test('dialog seeds active downloads, continues in background without cancelling, and reopens live without a duplicate start', async () => {
  await resetScenario();
  const license = () => find(root, (node) => node.tagName === 'INPUT' && node.attributes.type === 'checkbox');
  const progress = () => find(root, (node) => node.tagName === 'PROGRESS');

  showIntelDriverUpdateDialog('arc', '32.0.101.7000', release);
  assert.ok(button(root, 'Download'));
  const check = license();
  check.checked = true;
  check.dispatch('change');
  const downloadRequest = button(root, 'Download').click();
  assert.deepEqual(calls.start, [['arc', release.version, true]], 'explicit license acceptance starts through the controller once');
  assert.ok(button(root, 'Continue in background'));
  assert.ok(button(root, 'Cancel download'));
  assert.equal(license().disabled, true, 'license acceptance is locked once downloading starts');

  emitProgress('arc', release.version, 30, 100, 30);
  flushFrames();
  assert.equal(progress().value, 30);
  assert.match(root.textContent, /Downloading Intel driver\.\.\. 30%/);

  await button(root, 'Continue in background').click();
  assert.deepEqual(root.children, [], 'Continue in background closes the dialog');
  assert.deepEqual(calls.cancel, [], 'Continue in background must not cancel the transfer');
  assert.equal(getDriverDownload('arc').status, 'downloading');
  assert.equal(getDriverDownload('arc').percent, 30);

  showIntelDriverUpdateDialog('arc', '32.0.101.7000', release);
  assert.equal(button(root, 'Download'), null, 'reopening an active download skips the license gate');
  assert.ok(button(root, 'Continue in background'));
  assert.ok(button(root, 'Cancel download'));
  assert.equal(license().checked, true);
  assert.equal(license().disabled, true);
  assert.equal(progress().value, 30, 'reopened dialog seeds the controller progress');
  assert.equal(calls.start.length, 1, 'reopening never starts a duplicate backend download');

  const overlay = find(root, (node) => node.className === 'modal-overlay');
  await overlay.click();
  assert.ok(button(root, 'Cancel download'), 'backdrop click keeps the active dialog open');
  assert.deepEqual(calls.cancel, [], 'backdrop click never cancels');
  globalThis.document.dispatch('keydown', { key: 'Escape' });
  assert.ok(button(root, 'Cancel download'), 'Escape leaves the active dialog open');
  assert.deepEqual(calls.cancel, [], 'Escape never cancels');

  emitProgress('arc', release.version, 70, 100, 70);
  flushFrames();
  assert.equal(progress().value, 70);
  assert.match(root.textContent, /Downloading Intel driver\.\.\. 70%/);

  await button(root, 'Cancel download').click();
  assert.deepEqual(root.children, [], 'Cancel download closes the dialog');
  assert.deepEqual(calls.cancel, ['arc'], 'Cancel download cancels the backend transfer');
  assert.equal(getDriverDownload('arc').status, 'cancelled');
  starts[0].reject(new Error('Intel download cancelled'));
  await downloadRequest;
  flushFrames();
  assert.equal(listenersActive(), 1, 'controller retains its single progress subscription');
  function listenersActive() { return progressListeners.size; }
});

test('dialog seeds ready state without relabelling license, install marks the controller installed, and background completion notifies once', async () => {
  await resetScenario();
  const background = startDriverDownload('arc', release.version, {
    installed: '32.0.101.7000',
    release,
    acceptedIntelLicense: true,
  });
  starts[0].resolve({ downloaded: true, sizeBytes: 2048 });
  await background;
  flushFrames();
  assert.equal(getDriverDownload('arc').status, 'ready');
  assert.equal(calls.start.length, 1);

  let downloadedCallbacks = 0;
  showIntelDriverUpdateDialog('arc', '32.0.101.7000', release, false, () => { downloadedCallbacks += 1; });
  assert.ok(button(root, 'Install Now'), 'ready controller state seeds install actions');
  assert.ok(button(root, 'Install Later'));
  assert.equal(button(root, 'Download'), null, 'ready state requires no new license acceptance');
  const license = find(root, (node) => node.tagName === 'INPUT' && node.attributes.type === 'checkbox');
  assert.equal(license.checked, true);
  assert.equal(license.disabled, true);
  assert.equal(calls.start.length, 1, 'seeding ready state does not start a download');
  assert.match(root.textContent, /Driver download verified and ready to install\./);

  await button(root, 'Install Now').click();
  assert.deepEqual(calls.install, [['arc', release.version]]);
  assert.deepEqual(root.children, [], 'successful Install Now closes the dialog');
  assert.equal(getDriverDownload('arc').status, 'idle', 'install marks the ready download installed');
  assert.equal(downloadedCallbacks, 0, 'seeded ready state does not re-announce completion');

  // An idle dialog still reacts to a background download started elsewhere.
  showIntelDriverUpdateDialog('pro', '32.0.101.7000', release, false, () => { downloadedCallbacks += 1; });
  assert.ok(button(root, 'Download'));
  const backgroundPro = startDriverDownload('pro', release.version, {
    installed: '32.0.101.7000',
    release,
    acceptedIntelLicense: true,
  });
  flushFrames();
  assert.ok(button(root, 'Continue in background'), 'live controller update swaps to active actions');
  emitProgress('pro', release.version, 50, 100, 50);
  flushFrames();
  assert.match(root.textContent, /50%/);
  starts.at(-1).resolve({ downloaded: true, sizeBytes: 99 });
  await backgroundPro;
  flushFrames();
  assert.ok(button(root, 'Install Now'), 'background completion reaches the ready actions');
  assert.equal(downloadedCallbacks, 1, 'live completion notifies the owner exactly once');
  assert.equal(calls.start.length, 2);
  await button(root, 'Install Later').click();
});

test('dialog surfaces start rejection with retryable actions and keeps Escape and backdrop inert', async () => {
  await resetScenario();
  showIntelDriverUpdateDialog('arc', '32.0.101.7000', release);
  const check = find(root, (node) => node.tagName === 'INPUT' && node.attributes.type === 'checkbox');
  check.checked = true;
  check.dispatch('change');
  const request = button(root, 'Download').click();
  starts[0].reject(new Error('Intel download size does not match release page'));
  await request;
  flushFrames();
  assert.match(root.textContent, /Intel download size does not match release page/);
  assert.ok(button(root, 'Download'), 'failed download restores the retryable Download action');
  assert.ok(button(root, 'Cancel'));
  assert.equal(find(root, (node) => node.tagName === 'INPUT').checked, true);
  assert.equal(button(root, 'Download').disabled, false);

  const overlay = find(root, (node) => node.className === 'modal-overlay');
  await overlay.click();
  assert.ok(button(root, 'Download'), 'backdrop click leaves the dialog open');
  await button(root, 'Cancel').click();
  assert.deepEqual(root.children, []);
  assert.deepEqual(calls.cancel, [], 'closing an idle dialog never cancels');
});
