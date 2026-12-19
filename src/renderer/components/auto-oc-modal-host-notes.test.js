// Host failure-taxonomy presentation on the Auto Tuning audit rows
// (host-level failure taxonomy spec, slice S5).
//
// Runs the real exported row builders from auto-oc-modal.ts against a small
// Fake DOM, so the forwarded host fields, the benign pass note, the explicit
// Unverified state and the accessible health label are covered without a
// browser or a live host. The forwarding helper is the exact one both modal
// session adapters spread into AutoOcSoakStatus.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');

class FakeClassList {
  constructor(element) { this.element = element; }
  _set() { return new Set(this.element.className.split(/\s+/).filter(Boolean)); }
  _write(set) { this.element.className = [...set].join(' '); }
  add(...names) { const set = this._set(); for (const name of names) set.add(name); this._write(set); }
  remove(...names) { const set = this._set(); for (const name of names) set.delete(name); this._write(set); }
  contains(name) { return this._set().has(name); }
  toggle(name, force) {
    const set = this._set();
    const add = force === undefined ? !set.has(name) : Boolean(force);
    if (add) set.add(name); else set.delete(name);
    this._write(set);
    return add;
  }
  [Symbol.iterator]() { return this._set()[Symbol.iterator](); }
}

class FakeText {
  constructor(text) { this.nodeType = 3; this.textContent = String(text); this.parentNode = null; }
  contains() { return false; }
}

class FakeElement {
  constructor(tagName) {
    this.nodeType = 1;
    this.tagName = String(tagName).toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this._textContent = '';
    this.className = '';
    this.dataset = {};
    this.parentNode = null;
    this.style = {};
    this.scrollTop = 0;
    this.scrollLeft = 0;
    this.clientWidth = 120;
    this.clientHeight = 40;
    this.classList = new FakeClassList(this);
  }
  get id() { return this.attributes.id ?? ''; }
  set id(value) { this.attributes.id = String(value); }
  get title() { return this.attributes.title ?? ''; }
  set title(value) { this.attributes.title = String(value); }
  get hidden() { return Object.prototype.hasOwnProperty.call(this.attributes, 'hidden'); }
  set hidden(value) { if (value) this.attributes.hidden = ''; else delete this.attributes.hidden; }
  get disabled() { return Object.prototype.hasOwnProperty.call(this.attributes, 'disabled'); }
  set disabled(value) { if (value) this.attributes.disabled = ''; else delete this.attributes.disabled; }
  get value() { return this.attributes.value ?? ''; }
  set value(value) { this.attributes.value = String(value); }
  get isConnected() {
    let current = this;
    while (current) {
      if (globalThis.document && current === globalThis.document.body) return true;
      current = current.parentNode;
    }
    return false;
  }
  get parentElement() { return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null; }
  set textContent(value) {
    this._textContent = String(value);
    for (const child of this.children) if (child && typeof child === 'object') child.parentNode = null;
    this.children = [];
  }
  get textContent() {
    return this._textContent
      + this.children.map((child) => (child && typeof child === 'object' ? child.textContent ?? '' : String(child))).join('');
  }
  setAttribute(name, value) {
    if (name === 'class') { this.className = String(value); return; }
    if (name === 'hidden') { this.attributes.hidden = ''; return; }
    this.attributes[name] = String(value);
  }
  getAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attributes, name) ? this.attributes[name] : null; }
  hasAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attributes, name); }
  removeAttribute(name) { delete this.attributes[name]; }
  toggleAttribute(name, force) {
    const next = force === undefined ? !this.hasAttribute(name) : Boolean(force);
    if (next) this.setAttribute(name, ''); else this.removeAttribute(name);
    return next;
  }
  addEventListener(name, listener) {
    const list = this.listeners.get(name) ?? [];
    list.push(listener);
    this.listeners.set(name, list);
  }
  removeEventListener(name, listener) {
    this.listeners.set(name, (this.listeners.get(name) ?? []).filter((fn) => fn !== listener));
  }
  dispatchEvent() { return true; }
  _detach(child) {
    if (!child || typeof child !== 'object' || !child.parentNode) return;
    const parent = child.parentNode;
    if (Array.isArray(parent.children)) parent.children = parent.children.filter((entry) => entry !== child);
    child.parentNode = null;
  }
  append(...nodes) {
    for (const node of nodes) {
      if (node === null || node === undefined) continue;
      const child = typeof node === 'string' ? new FakeText(node) : node;
      if (child && typeof child === 'object') { this._detach(child); child.parentNode = this; }
      this.children.push(child);
    }
  }
  replaceChildren(...nodes) {
    for (const child of this.children) if (child && typeof child === 'object') child.parentNode = null;
    this.children = [];
    this.append(...nodes);
  }
  remove() {
    if (!this.parentNode) return;
    this.parentNode.children = this.parentNode.children.filter((child) => child !== this);
    this.parentNode = null;
  }
  contains(node) {
    if (this === node) return true;
    return this.children.some((child) => child && typeof child === 'object'
      && typeof child.contains === 'function' && child.contains(node));
  }
  descendants() {
    const out = [];
    const walk = (node) => {
      for (const child of node.children) {
        if (child && child.nodeType === 1) { out.push(child); walk(child); }
      }
    };
    walk(this);
    return out;
  }
  querySelectorAll(selector) {
    return this.descendants().filter((node) => node.matches(selector));
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  matches(selector) {
    return selector.split(',').map((part) => part.trim()).filter(Boolean).some((part) => {
      if (part.startsWith('.')) return this.classList.contains(part.slice(1));
      if (part.startsWith('#')) return this.id === part.slice(1);
      return this.tagName === part.toUpperCase();
    });
  }
  closest(selector) {
    let current = this;
    while (current) {
      if (current.matches(selector)) return current;
      current = current.parentElement;
    }
    return null;
  }
  getBoundingClientRect() {
    return { left: 0, top: 0, right: this.clientWidth, bottom: this.clientHeight, width: this.clientWidth, height: this.clientHeight };
  }
  focus() { if (globalThis.document) globalThis.document.activeElement = this; }
  click() {}
}

function createFakeEnv() {
  const documentElement = new FakeElement('html');
  const body = new FakeElement('body');
  documentElement.append(body);
  const docListeners = new Map();
  const document = {
    documentElement,
    body,
    activeElement: null,
    createElement: (tag) => new FakeElement(tag),
    createElementNS: (_ns, tag) => new FakeElement(tag),
    createTextNode: (text) => new FakeText(text),
    addEventListener: (name, listener) => {
      const list = docListeners.get(name) ?? [];
      list.push(listener);
      docListeners.set(name, list);
    },
    removeEventListener: (name, listener) => {
      docListeners.set(name, (docListeners.get(name) ?? []).filter((fn) => fn !== listener));
    },
    querySelector: (selector) => documentElement.querySelector(selector),
    querySelectorAll: (selector) => documentElement.querySelectorAll(selector),
    getElementById: (id) => documentElement.querySelector('#' + id),
  };
  const window = {
    arcPower: {},
    devicePixelRatio: 1,
    innerWidth: 1280,
    innerHeight: 800,
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    matchMedia: (query) => ({ matches: false, media: String(query), addEventListener() {}, removeEventListener() {} }),
  };
  const restores = [];
  function installGlobal(key, value) {
    const had = Object.prototype.hasOwnProperty.call(globalThis, key);
    const previous = globalThis[key];
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
    restores.push(() => {
      if (had) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value: previous });
      else delete globalThis[key];
    });
  }
  installGlobal('document', document);
  installGlobal('window', window);
  installGlobal('localStorage', { getItem: () => null, setItem() {}, removeItem() {} });
  installGlobal('CSS', { escape: (value) => String(value) });
  installGlobal('matchMedia', (query) => ({
    matches: false, media: String(query), addEventListener() {}, removeEventListener() {},
  }));
  installGlobal('requestAnimationFrame', () => 1);
  installGlobal('cancelAnimationFrame', () => {});
  return { document, window, body, restore() { while (restores.length) restores.pop()(); } };
}

const env = createFakeEnv();
const { autoOcHostTaxonomyFields, autoOcStepRowView, autoOcTableRow } =
  await import('./auto-oc-modal.ts');

function renderRow(step) {
  const view = autoOcStepRowView(step);
  const tr = autoOcTableRow(view);
  const cells = tr.children;
  const healthCell = cells[4];
  const glyph = healthCell.children[0];
  return { view, tr, cells, healthCell, glyph };
}

test('the host taxonomy is forwarded additively and segmentSummary becomes segmentWarning', () => {
  const fields = autoOcHostTaxonomyFields({
    verdictClass: 'benign',
    verdictReasons: [
      { code: 'segment-copy-evidence', class: 'benign' },
      { code: 'driver-sampler-errors', class: 'benign' },
    ],
    missingMetrics: ['telemetry', ''],
    freshSampleCount: 7,
    segmentSummary: { mode: 'copy-engine', verdict: 'inconclusive', failingGate: 'copy', segmentIndex: 2, extra: 1 },
  });
  assert.deepEqual(fields, {
    verdictClass: 'benign',
    verdictReasons: [
      { code: 'segment-copy-evidence', class: 'benign' },
      { code: 'driver-sampler-errors', class: 'benign' },
    ],
    missingMetrics: ['telemetry'],
    freshSampleCount: 7,
    segmentWarning: { mode: 'copy-engine', verdict: 'inconclusive', failingGate: 'copy', segmentIndex: 2 },
  });
});

test('a legacy status forwards nothing and spreading it changes nothing', () => {
  for (const legacy of [null, undefined, {}, { sampleCount: 3, state: 'completed', outcome: 'passed' }]) {
    assert.deepEqual(autoOcHostTaxonomyFields(legacy), {});
    const adapter = { ...legacy, outcome: 'passed', revertState: null };
    assert.deepEqual({ ...adapter, ...autoOcHostTaxonomyFields(legacy) }, adapter);
  }
});

test('a malformed host payload never invents a class, reason or segment note', () => {
  const fields = autoOcHostTaxonomyFields({
    verdictClass: 'excellent',
    verdictReasons: [null, 4, { code: 7, class: 9 }],
    missingMetrics: 'telemetry',
    freshSampleCount: Number.NaN,
    segmentSummary: { mode: 4 },
  });
  assert.deepEqual(fields, { verdictReasons: [] });
});

test('a benign host note on a passed row is visible text and keeps the pass mark', () => {
  const step = {
    stage: 'core', value: 100, state: 'passed', hostNote: true,
    causes: [{ kind: 'host-measurement', text: 'host note: copy engine not measured' }],
    detail: 'Passed with a host note: host note: copy engine not measured.',
    tempC: 60, vramTempC: 70,
  };
  const { view, tr, cells, healthCell, glyph } = renderRow(step);
  assert.match(view.result, /^Passed/);
  assert.match(view.result, /Host note: copy engine not measured/);
  assert.equal(view.pass, 'pass', 'benign note never changes the pass mark');
  assert.equal(view.glyph, '\u2713');
  assert.equal(healthCell.dataset.pass, 'pass');
  assert.equal(glyph.textContent, '\u2713');
  assert.match(glyph.getAttribute('aria-label'), /Passed/);
  assert.match(cells[2].textContent, /Host note: copy engine not measured/);
  assert.match(tr.title, /copy engine not measured/, 'the row title keeps the note');
});

test('an inconclusive host stop renders an explicit Unverified row with text and a label', () => {
  const step = {
    stage: 'core', value: 25, state: 'unverified',
    causes: [{ kind: 'host-measurement', text: 'Unverified: telemetry missing' }],
    detail: 'Unverified: Unverified: telemetry missing. The ladder stops; the pre-sweep settings are restored.',
  };
  const { view, cells, glyph } = renderRow(step);
  assert.match(view.result, /^Unverified: telemetry missing\./);
  assert.equal(view.passLabel, 'Unverified');
  assert.equal(glyph.getAttribute('aria-label'), 'Unverified');
  assert.equal(glyph.getAttribute('role'), 'img');
  assert.ok(glyph.textContent.length > 0, 'the health cell keeps its glyph');
  assert.match(cells[2].textContent, /Unverified/);
  assert.equal(cells[2].className, '', 'meaning is not carried by an error color alone');
});

test('the row names the highest-class reason while the title keeps every reason', () => {
  const step = {
    stage: 'core', value: 50, state: 'unverified',
    causes: [{ kind: 'whea', text: 'Failed: WHEA hardware error' }],
    detail: 'Unverified: host note: segment too short \u00b7 Unverified: stale samples \u00b7 Failed: WHEA hardware error',
  };
  const { view } = renderRow(step);
  assert.match(view.result, /WHEA hardware error/);
  assert.doesNotMatch(view.result, /segment too short/);
  assert.doesNotMatch(view.result, /stale samples/);
  assert.match(view.detail, /segment too short/);
  assert.match(view.detail, /stale samples/);
  assert.match(view.detail, /WHEA hardware error/);
});

test('a legacy row without host fields renders exactly as before', () => {
  const passed = autoOcStepRowView({ stage: 'core', value: 100, state: 'passed', tempC: 60 });
  assert.equal(passed.result, 'Passed');
  assert.equal(passed.pass, 'pass');
  assert.equal(passed.passLabel, 'Passed \u2014 clean health');
  assert.equal(passed.detail, 'Passed \u2014 clean health');
  const waiting = autoOcStepRowView({ stage: 'core', value: 100, state: 'pending' });
  assert.equal(waiting.result, 'Waiting');
  assert.equal(waiting.passLabel, 'Waiting for a verdict');
});

test('both modal session adapters forward the taxonomy and Unverified has state copy', () => {
  const modal = read('./auto-oc-modal.ts');
  assert.equal((modal.match(/\.\.\.autoOcHostTaxonomyFields\(latest\)/g) ?? []).length, 2,
    'pollSoak and pollSession both forward the host fields');
  assert.match(modal, /unverified: 'Unverified'/);
});
