// Monitoring page collapsible-card regression tests (collapsible-card rollout
// Phase 2). Runs the real monitoringPage.render against a small Fake DOM so the
// rendered heading/body/status tree, persistence wiring, toggle behavior and
// expand-redraw path are pinned without a browser or native host.

import test from 'node:test';
import assert from 'node:assert/strict';

const STABILITY_KEY = 'arcpower.monitoring.stabilityCollapsed.v1';
const METRICS_KEY = 'arcpower.monitoring.metricsCollapsed.v1';
const STABILITY_BODY_ID = 'monitoring-stability-collapse-body';
const METRICS_BODY_ID = 'monitoring-metrics-collapse-body';

function camelFromDataAttr(name) {
  return name.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
}

class FakeClassList {
  constructor(element) {
    this.element = element;
  }
  _set() {
    return new Set(this.element.className.split(/\s+/).filter(Boolean));
  }
  _write(set) {
    this.element.className = [...set].join(' ');
  }
  add(...names) {
    const set = this._set();
    for (const name of names) set.add(name);
    this._write(set);
  }
  remove(...names) {
    const set = this._set();
    for (const name of names) set.delete(name);
    this._write(set);
  }
  contains(name) {
    return this._set().has(name);
  }
  toggle(name, force) {
    const set = this._set();
    const add = force === undefined ? !set.has(name) : Boolean(force);
    if (add) set.add(name);
    else set.delete(name);
    this._write(set);
    return add;
  }
  [Symbol.iterator]() {
    return this._set()[Symbol.iterator]();
  }
}

class FakeText {
  constructor(text) {
    this.nodeType = 3;
    this.textContent = String(text);
    this.parentNode = null;
  }
  contains() {
    return false;
  }
}

function readAttribute(node, name) {
  if (Object.prototype.hasOwnProperty.call(node.attributes, name)) return node.attributes[name];
  if (name.startsWith('data-') && node.dataset) {
    const camel = camelFromDataAttr(name);
    if (Object.prototype.hasOwnProperty.call(node.dataset, camel)) return String(node.dataset[camel]);
  }
  return undefined;
}

function matchesCompound(node, compound) {
  if (compound === '*') return true;
  const tokenPattern = /\*|[a-zA-Z][\w-]*|#[\w-]+|\.[\w-]+|\[[\w-]+(?:=(?:"[^"]*"|'[^']*'|[^\]]*))?\]/y;
  let index = 0;
  let matched = false;
  while (index < compound.length) {
    tokenPattern.lastIndex = index;
    const match = tokenPattern.exec(compound);
    if (!match) return false;
    index = tokenPattern.lastIndex;
    matched = true;
    const token = match[0];
    if (token === '*') continue;
    if (token.startsWith('#')) {
      if (node.id !== token.slice(1)) return false;
    } else if (token.startsWith('.')) {
      if (!node.classList.contains(token.slice(1))) return false;
    } else if (token.startsWith('[')) {
      const inner = token.slice(1, -1);
      const eq = inner.indexOf('=');
      const name = eq >= 0 ? inner.slice(0, eq) : inner;
      let expected;
      if (eq >= 0) {
        expected = inner.slice(eq + 1);
        if ((expected.startsWith('"') && expected.endsWith('"')) || (expected.startsWith("'") && expected.endsWith("'"))) {
          expected = expected.slice(1, -1);
        }
      }
      const actual = readAttribute(node, name);
      if (actual === undefined) return false;
      if (eq >= 0 && actual !== expected) return false;
    } else if (node.tagName !== token.toUpperCase()) {
      return false;
    }
  }
  return matched;
}

function matchesComplex(node, selector) {
  const parts = selector.trim().split(/\s+/).filter(Boolean);
  if (!parts.length) return false;
  if (!matchesCompound(node, parts[parts.length - 1])) return false;
  let partIndex = parts.length - 2;
  let current = node.parentElement;
  while (partIndex >= 0 && current) {
    if (matchesCompound(current, parts[partIndex])) partIndex -= 1;
    current = current.parentElement;
  }
  return partIndex < 0;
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
    this.scrollHeight = 320;
    this.clientWidth = 120;
    this.clientHeight = 40;
    this.width = 0;
    this.height = 0;
    this.offsetWidth = 28;
    this.offsetHeight = 10;
    this.classList = new FakeClassList(this);
  }
  get id() { return this.attributes.id ?? ''; }
  set id(value) { this.attributes.id = String(value); }
  get title() { return this.attributes.title ?? ''; }
  set title(value) { this.attributes.title = String(value); }
  get hidden() { return Object.prototype.hasOwnProperty.call(this.attributes, 'hidden'); }
  set hidden(value) {
    if (value) this.attributes.hidden = '';
    else delete this.attributes.hidden;
  }
  get disabled() { return Object.prototype.hasOwnProperty.call(this.attributes, 'disabled'); }
  set disabled(value) {
    if (value) this.attributes.disabled = '';
    else delete this.attributes.disabled;
  }
  get value() { return this.attributes.value ?? ''; }
  set value(value) { this.attributes.value = String(value); }
  get parentElement() { return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null; }
  set textContent(value) {
    this._textContent = String(value);
    for (const child of this.children) if (child && typeof child === 'object') child.parentNode = null;
    this.children = [];
  }
  get textContent() {
    return this._textContent + this.children.map((child) => (child && typeof child === 'object' ? child.textContent ?? '' : String(child))).join('');
  }
  setAttribute(name, value) {
    if (name === 'class') {
      this.className = String(value);
      return;
    }
    if (name === 'hidden') {
      this.attributes.hidden = '';
      return;
    }
    this.attributes[name] = String(value);
  }
  getAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attributes, name) ? this.attributes[name] : null;
  }
  hasAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attributes, name);
  }
  removeAttribute(name) {
    delete this.attributes[name];
  }
  toggleAttribute(name, force) {
    const next = force === undefined ? !this.hasAttribute(name) : Boolean(force);
    if (next) this.setAttribute(name, '');
    else this.removeAttribute(name);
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
  dispatchEvent(event) {
    for (const listener of this.listeners.get(event.type) ?? []) listener(event);
    return true;
  }
  append(...nodes) {
    for (const node of nodes) {
      if (node === null || node === undefined) continue;
      const child = typeof node === 'string' ? new FakeText(node) : node;
      if (child && typeof child === 'object') child.parentNode = this;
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
    return this.children.some((child) => child && typeof child === 'object' && typeof child.contains === 'function' && child.contains(node));
  }
  descendants() {
    const out = [];
    const walk = (node) => {
      for (const child of node.children) {
        if (child && child.nodeType === 1) {
          out.push(child);
          walk(child);
        }
      }
    };
    walk(this);
    return out;
  }
  querySelectorAll(selector) {
    const selectors = selector.split(',').map((part) => part.trim()).filter(Boolean);
    const all = this.descendants();
    return all.filter((node) => selectors.some((sel) => matchesComplex(node, sel)));
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] ?? null;
  }
  matches(selector) {
    const selectors = selector.split(',').map((part) => part.trim()).filter(Boolean);
    return selectors.some((sel) => matchesComplex(this, sel));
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
  focus() {
    if (globalThis.document) globalThis.document.activeElement = this;
  }
  click() {
    if (this.disabled) return;
    for (const listener of this.listeners.get('click') ?? []) {
      listener({ target: this, currentTarget: this, preventDefault() {}, stopPropagation() {} });
    }
  }
}

class FakeCanvas extends FakeElement {
  constructor() {
    super('canvas');
    this.drawOps = { clearRect: 0, stroke: 0 };
    const canvas = this;
    this.context2d = {
      strokeStyle: '',
      lineWidth: 0,
      lineJoin: '',
      lineCap: '',
      setTransform() {},
      clearRect() { canvas.drawOps.clearRect += 1; },
      beginPath() {},
      moveTo() {},
      lineTo() {},
      stroke() { canvas.drawOps.stroke += 1; },
    };
  }
  getContext(kind) {
    return kind === '2d' ? this.context2d : null;
  }
}

function createFakeEnv(initialStorage = {}) {
  const storageMap = new Map(Object.entries(initialStorage));
  const writes = [];
  const localStorage = {
    getItem: (key) => (storageMap.has(key) ? storageMap.get(key) : null),
    setItem: (key, value) => {
      writes.push([key, String(value)]);
      storageMap.set(key, String(value));
    },
    removeItem: (key) => storageMap.delete(key),
  };

  const rafCallbacks = new Map();
  let nextRafId = 1;
  let nextTimerId = 1;
  const win = {
    arcPower: {
      fpsPoll: async () => null,
      stabilityRunStatus: async () => null,
      stabilityRunStart: async () => { throw new Error('unexpected stabilityRunStart'); },
      stabilityRunCancel: async () => {},
    },
    devicePixelRatio: 1,
    innerWidth: 1280,
    innerHeight: 800,
    requestAnimationFrame(callback) {
      const id = nextRafId++;
      rafCallbacks.set(id, callback);
      return id;
    },
    cancelAnimationFrame(id) {
      rafCallbacks.delete(id);
    },
    setInterval() {
      return nextTimerId++;
    },
    clearInterval() {},
    setTimeout() {
      return nextTimerId++;
    },
    clearTimeout() {},
    addEventListener() {},
    removeEventListener() {},
  };

  const docListeners = new Map();
  const documentElement = new FakeElement('html');
  documentElement.dataset.theme = 'dark';
  const body = new FakeElement('body');
  documentElement.append(body);
  const doc = {
    documentElement,
    body,
    activeElement: null,
    createElement: (tag) => (String(tag).toLowerCase() === 'canvas' ? new FakeCanvas() : new FakeElement(tag)),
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
  installGlobal('document', doc);
  installGlobal('window', win);
  installGlobal('localStorage', localStorage);
  installGlobal('HTMLCanvasElement', FakeCanvas);
  installGlobal('getComputedStyle', () => ({
    getPropertyValue: (name) => (name === '--accent' ? '#4cc2ff' : '#9aa4b2'),
    overflow: 'visible',
    overflowX: 'visible',
    overflowY: 'visible',
  }));
  // Reduced motion by default: every at-rest assertion below expects the
  // shared animated mode to settle synchronously. The dedicated animation
  // test flips this off and drives transitionend by hand.
  let reducedMotion = true;
  installGlobal('matchMedia', (query) => ({
    matches: reducedMotion && String(query).includes('prefers-reduced-motion'),
    media: String(query),
    addEventListener() {},
    removeEventListener() {},
  }));

  function flushRaf() {
    let guard = 0;
    while (rafCallbacks.size > 0 && guard < 20) {
      const entries = [...rafCallbacks.entries()];
      rafCallbacks.clear();
      for (const [, callback] of entries) callback(0);
      guard += 1;
    }
  }

  return {
    document: doc,
    window: win,
    localStorage,
    storageMap,
    writes,
    flushRaf,
    pendingRaf: () => rafCallbacks.size,
    setReducedMotion: (value) => { reducedMotion = Boolean(value); },
    restore() {
      while (restores.length) restores.pop()();
    },
  };
}

let monitoringPagePromise = null;
function loadMonitoringPage() {
  if (!monitoringPagePromise) {
    monitoringPagePromise = import('./monitoring.ts').then((mod) => mod.monitoringPage);
  }
  return monitoringPagePromise;
}

function makeState() {
  return {
    devices: [],
    deviceId: null,
    latestSamples: {},
    latestSample: null,
    osGpu: null,
    sysinfo: null,
    stabilityRun: null,
    stabilityReports: [],
  };
}

async function withMonitoring(initialStorage, run) {
  const env = createFakeEnv(initialStorage);
  const page = await loadMonitoringPage();
  const container = env.document.createElement('div');
  env.document.body.append(container);
  const state = makeState();
  const ctx = { store: { get: () => state, set: (patch) => Object.assign(state, patch) } };
  try {
    return await run({ env, page, container, state, ctx });
  } finally {
    page.leave();
    env.restore();
  }
}

function renderPage(env, page, container, ctx) {
  page.render(container, ctx);
  return container;
}

function elementChildren(node) {
  return node.children.filter((child) => child && child.nodeType === 1);
}

function directChildWithClass(node, className) {
  return elementChildren(node).find((child) => child.classList.contains(className)) ?? null;
}

function directChildByDataset(node, key, value) {
  return elementChildren(node).find((child) => child.dataset[key] === value) ?? null;
}

function metricsCard(container) {
  return container.querySelector('.telemetry-metrics-card');
}

function stabilityCard(container) {
  return container.querySelector('.stability-lab-panel');
}

function bodyById(root, id) {
  return root.querySelector('#' + id);
}

function assertNoInteractiveDescendants(toggle) {
  assert.equal(toggle.tagName, 'BUTTON');
  for (const descendant of toggle.descendants()) {
    assert.ok(
      !['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'A'].includes(descendant.tagName),
      'toggle must not contain interactive ' + descendant.tagName,
    );
    assert.ok(
      !/^(button|link|switch)$/.test(descendant.getAttribute('role') ?? ''),
      'toggle descendants must not carry interactive roles',
    );
  }
}

function totalClearRects(container) {
  return container.descendants()
    .filter((node) => node.tagName === 'CANVAS' && node.drawOps)
    .reduce((sum, node) => sum + node.drawOps.clearRect, 0);
}

test('renders both monitoring cards with collapsible roots, headings, toggles and bodies', async () => {
  await withMonitoring({}, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);

    // Stability test card
    const stability = stabilityCard(container);
    assert.ok(stability, 'stability card renders');
    assert.equal(stability.tagName, 'SECTION');
    for (const cls of ['card', 'stability-lab-panel', 'collapsible-card']) {
      assert.ok(stability.classList.contains(cls), 'stability root has .' + cls);
    }
    assert.equal(stability.dataset.stabilityLab, 'true');

    const stabilityHeading = directChildWithClass(stability, 'telemetry-section-heading');
    assert.ok(stabilityHeading, 'stability heading exists');
    assert.ok(stabilityHeading.classList.contains('collapsible-section-heading'));
    assert.ok(stabilityHeading.classList.contains('collapsible-card-heading'));
    assert.equal(elementChildren(stabilityHeading).length, 2, 'heading holds toggle and status badge');

    const stabilityToggle = stabilityHeading.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]');
    assert.ok(stabilityToggle, 'stability toggle rendered');
    assert.equal(stabilityToggle.tagName, 'BUTTON');
    assert.equal(stabilityToggle.getAttribute('type'), 'button');
    assert.ok(stabilityToggle.classList.contains('collapsible-section-toggle'));
    assert.equal(stabilityToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(stabilityToggle.getAttribute('aria-label'), 'Collapse Stability test');
    assert.equal(stabilityToggle.title, 'Collapse Stability test');
    assert.equal(stabilityToggle.querySelector('.card-title')?.textContent, 'Stability test');
    assert.equal(
      stabilityToggle.querySelector('.card-note')?.textContent,
      'Runs a bounded workload on the selected GPU while sampling telemetry.',
    );
    const stabilityChevron = stabilityToggle.querySelector('.collapsible-section-chevron');
    assert.ok(stabilityChevron, 'stability chevron exists');
    assert.equal(stabilityChevron.textContent, '▾');
    assert.equal(stabilityHeading.children[0], stabilityToggle, 'toggle is first heading child');
    assertNoInteractiveDescendants(stabilityToggle);

    const stabilityBadge = stabilityHeading.children[1];
    assert.ok(stabilityBadge.classList.contains('telemetry-live-badge'));
    assert.equal(stabilityBadge.dataset.stabilityStatus, 'true');
    assert.equal(stabilityBadge.parentNode, stabilityHeading);
    assert.equal(stabilityToggle.contains(stabilityBadge), false, 'status badge sibling outside toggle');
    assert.equal(stabilityBadge.hidden, false);

    const stabilityBody = bodyById(stability, STABILITY_BODY_ID);
    assert.ok(stabilityBody, 'stability body rendered');
    assert.equal(stabilityBody.tagName, 'DIV');
    assert.ok(stabilityBody.classList.contains('stability-lab-body'));
    assert.ok(stabilityBody.classList.contains('collapsible-card-body'));
    assert.equal(stabilityBody.classList.contains('is-hidden'), false);
    assert.equal(stabilityBody.hidden, false);
    assert.equal(stabilityToggle.getAttribute('aria-controls'), stabilityBody.id);
    assert.equal(elementChildren(stabilityBody).length, 4, 'body holds controls, params, counters, note');
    assert.ok(stabilityBody.querySelector('.stability-lab-controls'));
    assert.ok(stabilityBody.querySelector('[data-stability-params]'));
    assert.ok(stabilityBody.querySelector('[data-stability-counters]'));
    assert.ok(stabilityBody.querySelector('[data-stability-note]'));

    const stressDialog = directChildByDataset(stability, 'stabilityStressDialog', 'true');
    assert.ok(stressDialog, 'stress dialog remains a direct child of the card');
    assert.ok(stressDialog.classList.contains('stress-dialog'));
    assert.equal(stressDialog.parentNode, stability);
    assert.equal(stability.children.length, 3, 'card children are heading, body, stress dialog');
    assert.equal(stability.children[0], stabilityHeading);
    assert.equal(stability.children[1], stabilityBody);
    assert.equal(stability.children[2], stressDialog);
    assert.equal(stabilityBody.contains(stressDialog), false, 'stress dialog must not be inside the collapse body');

    // Metrics outer card
    const metrics = metricsCard(container);
    assert.ok(metrics, 'metrics card renders');
    assert.equal(metrics.tagName, 'SECTION');
    for (const cls of ['card', 'arc-surface-card', 'telemetry-metrics-card', 'collapsible-card']) {
      assert.ok(metrics.classList.contains(cls), 'metrics root has .' + cls);
    }

    const metricsHeading = directChildWithClass(metrics, 'telemetry-section-heading');
    assert.ok(metricsHeading, 'metrics heading exists');
    assert.ok(metricsHeading.classList.contains('collapsible-section-heading'));
    assert.ok(metricsHeading.classList.contains('collapsible-card-heading'));
    assert.equal(elementChildren(metricsHeading).length, 2);

    const metricsToggle = metricsHeading.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]');
    assert.ok(metricsToggle, 'metrics toggle rendered');
    assert.equal(metricsToggle.tagName, 'BUTTON');
    assert.equal(metricsToggle.getAttribute('type'), 'button');
    assert.ok(metricsToggle.classList.contains('collapsible-section-toggle'));
    assert.equal(metricsToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(metricsToggle.getAttribute('aria-label'), 'Collapse Metrics');
    assert.equal(metricsToggle.title, 'Collapse Metrics');
    assert.equal(metricsToggle.querySelector('.card-title')?.textContent, 'Metrics');
    assert.equal(
      metricsToggle.querySelector('.card-note')?.textContent,
      'Choose a section to expand its complete live readout.',
    );
    const metricsChevron = metricsToggle.querySelector('.collapsible-section-chevron');
    assert.ok(metricsChevron);
    assert.equal(metricsChevron.textContent, '▾');
    assert.equal(metricsHeading.children[0], metricsToggle);
    assertNoInteractiveDescendants(metricsToggle);

    const gpuBadge = metricsHeading.children[1];
    assert.ok(gpuBadge.classList.contains('telemetry-live-badge'));
    assert.equal(gpuBadge.textContent, '0 GPUs');
    assert.equal(gpuBadge.parentNode, metricsHeading);
    assert.equal(metricsToggle.contains(gpuBadge), false, 'GPU count badge sibling outside toggle');
    assert.equal(gpuBadge.hidden, false);

    const metricsBody = bodyById(metrics, METRICS_BODY_ID);
    assert.ok(metricsBody, 'metrics body rendered');
    assert.equal(metricsBody.tagName, 'DIV');
    assert.ok(metricsBody.classList.contains('telemetry-metrics'));
    assert.ok(metricsBody.classList.contains('collapsible-card-body'));
    assert.equal(metricsBody.classList.contains('is-hidden'), false);
    assert.equal(metricsBody.hidden, false);
    assert.equal(metricsToggle.getAttribute('aria-controls'), metricsBody.id);
    assert.equal(metrics.children.length, 2, 'metrics card holds heading and body only');
    assert.equal(metrics.children[0], metricsHeading);
    assert.equal(metrics.children[1], metricsBody);

    const innerPanels = elementChildren(metricsBody).filter((child) => child.classList.contains('telemetry-panel'));
    assert.ok(innerPanels.length >= 2, 'inner telemetry panels remain direct body children');
    for (const panel of innerPanels) {
      const head = panel.querySelector('.telemetry-panel-head');
      const innerBody = panel.querySelector('.telemetry-panel-body');
      assert.ok(head);
      assert.equal(head.tagName, 'BUTTON');
      assert.ok(innerBody);
      assert.equal(innerBody.hidden, false, 'inner readout panels default open');
    }

    // Build/render never writes storage.
    assert.deepEqual(env.writes, []);
  });
});

test('reads persisted collapsed state on build without writing storage', async () => {
  await withMonitoring({ [STABILITY_KEY]: 'true', [METRICS_KEY]: 'true' }, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);

    const stability = stabilityCard(container);
    const stabilityBody = bodyById(stability, STABILITY_BODY_ID);
    const stabilityToggle = stability.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]');
    assert.equal(stabilityBody.hidden, true);
    assert.equal(stabilityBody.classList.contains('is-hidden'), true);
    assert.equal(stabilityToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(stabilityToggle.getAttribute('aria-label'), 'Expand Stability test');
    assert.equal(stabilityToggle.title, 'Expand Stability test');
    assert.equal(stabilityToggle.querySelector('.collapsible-section-chevron').textContent, '▸');
    const stabilityHeading = directChildWithClass(stability, 'telemetry-section-heading');
    assert.equal(stabilityHeading.children[1].dataset.stabilityStatus, 'true');
    assert.equal(stabilityHeading.children[1].hidden, false, 'status badge stays visible when collapsed');
    const stressDialog = directChildByDataset(stability, 'stabilityStressDialog', 'true');
    assert.equal(stability.children[2], stressDialog, 'stress dialog stays a direct sibling after body');

    const metrics = metricsCard(container);
    const metricsBody = bodyById(metrics, METRICS_BODY_ID);
    const metricsToggle = metrics.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]');
    assert.equal(metricsBody.hidden, true);
    assert.equal(metricsBody.classList.contains('is-hidden'), true);
    assert.equal(metricsToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(metricsToggle.getAttribute('aria-label'), 'Expand Metrics');
    assert.equal(metricsToggle.title, 'Expand Metrics');
    assert.equal(metricsToggle.querySelector('.collapsible-section-chevron').textContent, '▸');
    const metricsHeading = directChildWithClass(metrics, 'telemetry-section-heading');
    assert.equal(metricsHeading.children[1].textContent, '0 GPUs');
    assert.equal(metricsHeading.children[1].hidden, false, 'GPU badge stays visible when collapsed');
    for (const innerBody of metricsBody.querySelectorAll('.telemetry-panel-body')) {
      assert.equal(innerBody.hidden, false, 'inner panels keep their own default-open state');
    }

    assert.deepEqual(env.writes, [], 'reading persisted state on build must not write storage');
  });
});

test("only the exact stored string 'true' collapses either monitoring card", async () => {
  await withMonitoring({ [STABILITY_KEY]: 'TRUE', [METRICS_KEY]: '1' }, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);
    assert.equal(bodyById(stabilityCard(container), STABILITY_BODY_ID).hidden, false);
    assert.equal(bodyById(metricsCard(container), METRICS_BODY_ID).hidden, false);
    assert.deepEqual(env.writes, []);
  });
});

test('toggling the stability card persists the registry key and updates aria, chevron and body in place', async () => {
  await withMonitoring({}, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);
    const stability = stabilityCard(container);
    const heading = directChildWithClass(stability, 'telemetry-section-heading');
    const toggle = heading.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]');
    const body = bodyById(stability, STABILITY_BODY_ID);
    const badge = heading.children[1];
    const start = stability.querySelector('[data-stability-start]');
    const stressDialog = directChildByDataset(stability, 'stabilityStressDialog', 'true');
    const chevron = toggle.querySelector('.collapsible-section-chevron');
    assert.equal(env.writes.length, 0);

    toggle.click();
    assert.equal(body.hidden, true);
    assert.equal(body.classList.contains('is-hidden'), true);
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(toggle.getAttribute('aria-label'), 'Expand Stability test');
    assert.equal(toggle.title, 'Expand Stability test');
    assert.equal(chevron.textContent, '▸');
    assert.deepEqual(env.writes, [[STABILITY_KEY, 'true']]);

    // No DOM rebuild on toggle; live nodes stay identical and in place.
    assert.equal(stabilityCard(container), stability);
    assert.equal(bodyById(stability, STABILITY_BODY_ID), body);
    assert.equal(stability.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]'), toggle);
    assert.equal(stability.querySelector('[data-stability-start]'), start);
    assert.equal(stability.querySelector('[data-stability-status]'), badge);
    assert.equal(badge.parentNode, heading);
    assert.equal(stressDialog.parentNode, stability);
    assert.equal(stability.children[2], stressDialog);
    assert.equal(body.contains(stressDialog), false);

    toggle.click();
    assert.equal(body.hidden, false);
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(toggle.getAttribute('aria-label'), 'Collapse Stability test');
    assert.equal(toggle.title, 'Collapse Stability test');
    assert.equal(chevron.textContent, '▾');
    assert.deepEqual(env.writes, [[STABILITY_KEY, 'true'], [STABILITY_KEY, 'false']]);
    assert.equal(stabilityCard(container), stability);
    assert.equal(bodyById(stability, STABILITY_BODY_ID), body);
  });
});

test('toggling the metrics outer card persists its registry key and leaves inner panel collapse untouched', async () => {
  await withMonitoring({}, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);
    env.flushRaf();
    const metrics = metricsCard(container);
    const heading = directChildWithClass(metrics, 'telemetry-section-heading');
    const toggle = heading.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]');
    const body = bodyById(metrics, METRICS_BODY_ID);
    const badge = heading.children[1];
    const firstPanel = body.querySelector('.telemetry-panel');
    const innerHead = firstPanel.querySelector('.telemetry-panel-head');
    const innerBody = firstPanel.querySelector('.telemetry-panel-body');
    const innerChevron = innerHead.querySelector('.telemetry-panel-chevron');
    const outerChevron = toggle.querySelector('.collapsible-section-chevron');
    assert.equal(env.writes.length, 0);

    // Inner panel collapse keeps its own closure state and writes no storage.
    innerHead.click();
    assert.equal(innerBody.hidden, true);
    assert.equal(innerHead.getAttribute('aria-expanded'), 'false');
    assert.equal(innerChevron.textContent, '▸');
    assert.equal(body.hidden, false, 'inner collapse never collapses the outer card');
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.deepEqual(env.writes, []);
    innerHead.click();
    assert.equal(innerBody.hidden, false);
    assert.equal(innerHead.getAttribute('aria-expanded'), 'true');
    assert.equal(innerChevron.textContent, '▾');

    // Outer card collapse persists once and never mutates inner panel state.
    innerHead.click(); // collapse first inner panel again to observe preservation
    toggle.click();
    assert.equal(body.hidden, true);
    assert.equal(body.classList.contains('is-hidden'), true);
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(toggle.getAttribute('aria-label'), 'Expand Metrics');
    assert.equal(toggle.title, 'Expand Metrics');
    assert.equal(outerChevron.textContent, '▸');
    assert.equal(env.pendingRaf(), 0, 'collapsing does not schedule a redraw');
    assert.deepEqual(env.writes, [[METRICS_KEY, 'true']]);
    assert.equal(innerBody.hidden, true, 'inner panel state preserved across outer collapse');
    assert.equal(innerHead.getAttribute('aria-expanded'), 'false');
    assert.equal(metricsCard(container), metrics);
    assert.equal(bodyById(metrics, METRICS_BODY_ID), body);
    assert.equal(metrics.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]'), toggle);
    assert.equal(metrics.querySelector('[data-telemetry-panel]'), firstPanel);
    assert.equal(badge.parentNode, heading);
    assert.equal(metrics.children[1], body);

    // Expanding persists false and restores visibility in place.
    toggle.click();
    assert.equal(body.hidden, false);
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(toggle.getAttribute('aria-label'), 'Collapse Metrics');
    assert.equal(outerChevron.textContent, '▾');
    assert.deepEqual(env.writes, [[METRICS_KEY, 'true'], [METRICS_KEY, 'false']]);
    assert.equal(metricsCard(container), metrics);
    assert.equal(bodyById(metrics, METRICS_BODY_ID), body);
    assert.equal(innerBody.hidden, true, 'inner panel remains independently collapsed');
    env.flushRaf();
  });
});

test('expanding the metrics card schedules redrawAll(true) after the body becomes visible', async () => {
  await withMonitoring({}, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);
    env.flushRaf();
    const metrics = metricsCard(container);
    const toggle = metrics.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]');
    const body = bodyById(metrics, METRICS_BODY_ID);
    const baseline = totalClearRects(container);
    assert.ok(baseline > 0, 'initial redraw paints the canvases');

    toggle.click(); // collapse
    env.flushRaf();
    assert.equal(body.hidden, true);
    assert.equal(totalClearRects(container), baseline, 'collapse does not redraw');
    assert.equal(env.pendingRaf(), 0);

    toggle.click(); // expand
    assert.equal(body.hidden, false, 'body is visible before the redraw frame is scheduled');
    assert.ok(env.pendingRaf() > 0, 'expand schedules a redraw frame');
    env.flushRaf();
    assert.ok(totalClearRects(container) > baseline, 'expand redraws every sparkline canvas');
    assert.deepEqual(env.writes, [[METRICS_KEY, 'true'], [METRICS_KEY, 'false']]);
  });
});

test('a metrics card loaded while collapsed redraws on first expand', async () => {
  await withMonitoring({ [METRICS_KEY]: 'true' }, async ({ env, page, container, ctx }) => {
    renderPage(env, page, container, ctx);
    env.flushRaf();
    const metrics = metricsCard(container);
    const toggle = metrics.querySelector('[aria-controls="' + METRICS_BODY_ID + '"]');
    const body = bodyById(metrics, METRICS_BODY_ID);
    assert.equal(body.hidden, true);
    assert.deepEqual(env.writes, [], 'build never writes storage');
    const baseline = totalClearRects(container);

    toggle.click();
    assert.equal(body.hidden, false);
    assert.ok(env.pendingRaf() > 0, 'first expand schedules a redraw');
    env.flushRaf();
    assert.ok(totalClearRects(container) > baseline, 'first expand redraws the hidden canvases');
    assert.deepEqual(env.writes, [[METRICS_KEY, 'false']]);
  });
});

test('collapse runs the shared animated mode: height transition first, hidden only at rest, persistence and chevron preserved', async () => {
  await withMonitoring({}, async ({ env, page, container, ctx }) => {
    env.setReducedMotion(false);
    renderPage(env, page, container, ctx);
    const stability = stabilityCard(container);
    const heading = directChildWithClass(stability, 'telemetry-section-heading');
    const toggle = heading.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]');
    const body = bodyById(stability, STABILITY_BODY_ID);
    const chevron = toggle.querySelector('.collapsible-section-chevron');
    const stressDialog = directChildByDataset(stability, 'stabilityStressDialog', 'true');

    toggle.click();
    // The body stays in the layout while the height transition runs; only
    // the zero state class and the target height are applied.
    assert.equal(body.hidden, false, 'hidden is restored at rest, not at transition start');
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.classList.contains('is-collapsed'), true);
    assert.equal(body.style.height, '0px');
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(chevron.textContent, '▸');
    assert.deepEqual(env.writes, [[STABILITY_KEY, 'true']]);

    body.dispatchEvent({ type: 'transitionend', target: body, propertyName: 'height' });
    assert.equal(body.hidden, true, 'transitionend settles hidden at rest');
    assert.equal(body.classList.contains('is-hidden'), true);
    assert.equal(body.style.height, '');
    assert.equal(stressDialog.parentNode, stability, 'stress dialog stays a direct sibling');

    toggle.click();
    assert.equal(body.hidden, false, 'expand lifts hidden before measuring');
    assert.equal(body.classList.contains('is-collapsed'), false);
    assert.equal(body.style.height, '320px');
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(chevron.textContent, '▾');
    body.dispatchEvent({ type: 'transitionend', target: body, propertyName: 'height' });
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.style.height, '');
    assert.deepEqual(env.writes, [[STABILITY_KEY, 'true'], [STABILITY_KEY, 'false']]);
    env.flushRaf();
  });
});

test('existing stability data hooks and live update path continue working inside the collapsible body', async () => {
  await withMonitoring({}, async ({ env, page, container, state, ctx }) => {
    renderPage(env, page, container, ctx);
    const stability = stabilityCard(container);
    const toggle = stability.querySelector('[aria-controls="' + STABILITY_BODY_ID + '"]');
    assert.equal(stability.dataset.stabilityLab, 'true');
    assert.ok(stability.querySelector('[data-stability-status]'));
    assert.ok(stability.querySelector('[data-stability-params]'));
    assert.ok(stability.querySelector('[data-stability-counters]'));
    assert.ok(stability.querySelector('[data-stability-note]'));
    assert.ok(stability.querySelector('[data-stability-start]'));
    assert.ok(stability.querySelector('[data-stability-cancel]'));
    assert.ok(stability.querySelector('.stability-lab-device'));
    assert.ok(stability.querySelector('.stability-lab-cadence'));
    assert.ok(stability.querySelector('.stability-lab-duration'));
    assert.ok(stability.querySelector('.stability-lab-load-profile'));
    assert.ok(stability.querySelectorAll('.stability-lab-controls label').length >= 4);
    assert.ok(stability.querySelector('[data-stability-stress-dialog]'));

    const badge = stability.querySelector('[data-stability-status]');
    const heading = directChildWithClass(stability, 'telemetry-section-heading');
    const counters = stability.querySelector('[data-stability-counters]');
    const params = stability.querySelector('[data-stability-params]');
    const note = stability.querySelector('[data-stability-note]');
    assert.equal(badge.textContent, 'Ready');
    assert.equal(counters.textContent, 'No run yet');
    assert.match(params.textContent, /Autonomous/);
    assert.equal(note.textContent, 'Runs stay tied to the selected physical GPU.');

    // Collapse, then run the page's live update path against the existing DOM.
    toggle.click();
    page.onUpdate(container, ctx);
    assert.equal(stabilityCard(container), stability, 'onUpdate does not rebuild the card');
    assert.equal(stability.querySelector('[data-stability-status]'), badge);
    assert.equal(badge.parentNode, heading, 'live badge stays a heading sibling while collapsed');
    assert.equal(stability.querySelector('[data-stability-counters]'), counters);
    assert.equal(stability.querySelector('[data-stability-params]'), params);
    assert.equal(stability.querySelector('[data-stability-note]'), note);
    assert.equal(counters.textContent, 'No run yet');
    assert.match(params.textContent, /Autonomous/);
    assert.deepEqual(env.writes, [[STABILITY_KEY, 'true']], 'live updates never write collapse storage');
    assert.equal(state.stabilityRun, null);
  });
});
