// Graphics page Display Effects collapsible-card regression tests
// (collapsible-card rollout, Phase 2 partitioned slice). Runs the real
// renderScreenPostprocessCard against a small Fake DOM so the outer card
// structure, persistence wiring, in-place toggle behavior, inner-card
// preservation and source pins are covered without a browser or native host.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const CARD_ID = 'graphicsDisplayEffects';
const STORAGE_KEY = 'arcpower.graphics.displayEffectsCollapsed.v1';
const BODY_ID = 'graphics-display-effects-collapse-body';
const CARD_NAME = 'Arc Image Scaling & Sharpening';
const SUBTITLE = 'Choose your effects. Then press Scale to apply them to a game.';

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
  get valueAsNumber() { return Number(this.attributes.value ?? 0); }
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
    if (!event || typeof event !== 'object') return true;
    const normalized = {
      preventDefault() {},
      stopPropagation() {},
      ...event,
      type: event.type,
      target: event.target ?? this,
      currentTarget: event.currentTarget ?? this,
    };
    for (const listener of this.listeners.get(normalized.type) ?? []) listener(normalized);
    return true;
  }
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
      if (child && typeof child === 'object') {
        this._detach(child);
        child.parentNode = this;
      }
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
  insertAdjacentElement(position, node) {
    const parent = this.parentNode;
    if (!parent || !node) return null;
    if (node.parentNode) node.parentNode.children = node.parentNode.children.filter((entry) => entry !== node);
    const index = parent.children.indexOf(this);
    const insertAt = position === 'afterend' ? index + 1 : index;
    node.parentNode = parent;
    parent.children.splice(Math.max(0, insertAt), 0, node);
    return node;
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
    this.dispatchEvent({ type: 'click', target: this });
  }
}

class FakeMutationObserver {
  constructor(callback) {
    this.callback = callback;
  }
  observe() {}
  disconnect() {}
  takeRecords() { return []; }
}

function baseSharpeningState(overrides = {}) {
  return {
    value: { enabled: true, percentage: 50 },
    overrideCount: 0,
    runtimeReady: true,
    capturePaused: false,
    asrPaused: false,
    provider: 'screen',
    requiresRestart: false,
    launchSupported: false,
    active: false,
    reason: null,
    selection: { phase: 'idle', secondsRemaining: 0, targetName: null },
    legacyIntegrations: [],
    legacyManifestStatus: 'clear',
    ...overrides,
  };
}

function baseAsrState(overrides = {}) {
  return {
    value: { enabled: false },
    runtimeReady: true,
    asrPaused: false,
    requiresRestart: false,
    active: false,
    reason: null,
    ...overrides,
  };
}

function createFakeEnv() {
  const storageMap = new Map();
  const writes = [];
  const localStorage = {
    getItem: (key) => (storageMap.has(key) ? storageMap.get(key) : null),
    setItem: (key, value) => {
      writes.push([key, String(value)]);
      storageMap.set(key, String(value));
    },
    removeItem: (key) => storageMap.delete(key),
  };

  const apiState = {
    sharpening: baseSharpeningState(),
    asr: baseAsrState(),
    hotkey: { accelerator: 'Alt+F10', registered: true },
    statusListeners: new Set(),
    settingsListeners: new Set(),
  };

  const api = {
    postprocessSharpeningGet: () => Promise.resolve({ ...apiState.sharpening, value: { ...apiState.sharpening.value } }),
    arcSuperResolutionGet: () => Promise.resolve({ ...apiState.asr, value: { ...apiState.asr.value } }),
    postprocessSharpeningHotkeyGet: () => Promise.resolve({ ...apiState.hotkey }),
    onPostprocessSharpeningStatus: (callback) => {
      apiState.statusListeners.add(callback);
      return () => apiState.statusListeners.delete(callback);
    },
    onPostprocessGlobalSettingsUpdated: (callback) => {
      apiState.settingsListeners.add(callback);
      return () => apiState.settingsListeners.delete(callback);
    },
    postprocessSharpeningSet: async (value) => ({ ...apiState.sharpening, value: { ...value } }),
    arcSuperResolutionSet: async (value) => ({ ...apiState.asr, value: { ...value } }),
    postprocessSharpeningWindowStop: async () => ({ selection: { phase: 'idle', secondsRemaining: 0, targetName: null } }),
    postprocessSharpeningWindowSelect: async () => undefined,
    postprocessSharpeningHotkeySet: async (accelerator) => ({ accelerator, registered: accelerator !== 'None' }),
  };

  const docListeners = new Map();
  const documentElement = new FakeElement('html');
  const body = new FakeElement('body');
  documentElement.append(body);
  const doc = {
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

  const win = {
    arcPower: api,
    devicePixelRatio: 1,
    innerWidth: 1280,
    innerHeight: 800,
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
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
  installGlobal('MutationObserver', FakeMutationObserver);
  installGlobal('getComputedStyle', () => ({
    getPropertyValue: (name) => (name === '--accent' ? '#4cc2ff' : '#9aa4b2'),
    overflow: 'visible',
    overflowX: 'visible',
    overflowY: 'visible',
  }));
  installGlobal('requestAnimationFrame', () => 1);
  installGlobal('cancelAnimationFrame', () => {});
  installGlobal('CSS', { escape: (value) => String(value) });
  // Reduced motion by default so at-rest assertions see the shared animated
  // mode settle synchronously; the animation test flips this off.
  let reducedMotion = true;
  installGlobal('matchMedia', (query) => ({
    matches: reducedMotion && String(query).includes('prefers-reduced-motion'),
    media: String(query),
    addEventListener() {},
    removeEventListener() {},
  }));

  function reset(initialStorage = {}) {
    storageMap.clear();
    for (const [key, value] of Object.entries(initialStorage)) storageMap.set(key, String(value));
    writes.length = 0;
    body.replaceChildren();
    doc.activeElement = null;
    apiState.statusListeners.clear();
    apiState.settingsListeners.clear();
    apiState.sharpening = baseSharpeningState();
    apiState.asr = baseAsrState();
    apiState.hotkey = { accelerator: 'Alt+F10', registered: true };
  }

  function emitStatus(status) {
    for (const listener of [...apiState.statusListeners]) listener(status);
  }
  function emitSettings(update) {
    for (const listener of [...apiState.settingsListeners]) listener(update);
  }

  return {
    document: doc,
    window: win,
    api,
    apiState,
    localStorage,
    storageMap,
    writes,
    reset,
    emitStatus,
    emitSettings,
    setReducedMotion: (value) => { reducedMotion = Boolean(value); },
    restore() {
      while (restores.length) restores.pop()();
    },
  };
}

const env = createFakeEnv();
const { renderScreenPostprocessCard } = await import('./sharpening.ts');
const { CARD_COLLAPSE_REGISTRY } = await import('../pure/card-collapse.ts');

async function settle() {
  for (let index = 0; index < 8; index += 1) await Promise.resolve();
}

function elementChildren(node) {
  return node.children.filter((child) => child && child.nodeType === 1);
}

function directChildWithClass(node, className) {
  return elementChildren(node).find((child) => child.classList.contains(className)) ?? null;
}

function fire(node, type, init = {}) {
  node.dispatchEvent({ type, ...init });
}

function assertNoInteractiveDescendants(toggle) {
  assert.equal(toggle.tagName, 'BUTTON');
  for (const descendant of toggle.descendants()) {
    assert.ok(
      !['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'A', 'DETAILS', 'SUMMARY'].includes(descendant.tagName),
      'toggle must not contain interactive ' + descendant.tagName,
    );
    assert.ok(
      !/^(button|link|switch|combobox|listbox|option|slider)$/.test(descendant.getAttribute('role') ?? ''),
      'toggle descendants must not carry interactive roles',
    );
    assert.equal(descendant.getAttribute('tabindex'), null, 'toggle descendants must not be focusable');
  }
}

function assertNoInnerCollapse(root, body) {
  assert.equal(root.querySelectorAll('[aria-controls]').length, 1, 'only the outer toggle carries aria-controls');
  assert.equal(body.querySelectorAll('.collapsible-section-toggle').length, 0);
  assert.equal(body.querySelectorAll('.collapsible-section-chevron').length, 0);
  assert.equal(body.querySelectorAll('.collapsible-card').length, 0);
  assert.equal(body.querySelectorAll('.collapsible-card-heading').length, 0);
  assert.equal(body.querySelectorAll('.collapsible-card-body').length, 0);
  assert.equal(body.querySelectorAll('button[aria-expanded]').length, 0, 'no inner collapse button exists in the body');

  for (const selector of ['.sharpening-card', '.asr-card', '.postprocess-window-panel']) {
    const panel = body.querySelector(selector);
    assert.ok(panel, selector + ' renders inside the outer body');
    assert.equal(panel.querySelectorAll('[aria-controls]').length, 0, selector + ' has no inner collapse control');
    assert.equal(panel.querySelectorAll('.collapsible-section-toggle').length, 0, selector + ' has no inner toggle');
    assert.equal(panel.querySelectorAll('.collapsible-section-chevron').length, 0, selector + ' has no inner chevron');
  }
}

function renderCard(options = {}) {
  const card = renderScreenPostprocessCard(options.onStateChange, options.onUnmount);
  env.document.body.append(card);
  return card;
}

test('renders the outer Display Effects card as one collapsible card with preserved structure and selectors', async () => {
  env.reset();
  const root = renderCard();
  await settle();

  assert.equal(root.tagName, 'SECTION');
  for (const cls of ['card', 'graphics-card', 'postprocess-suite-card', 'collapsible-card']) {
    assert.ok(root.classList.contains(cls), 'root has .' + cls);
  }

  const heading = directChildWithClass(root, 'postprocess-suite-header');
  assert.ok(heading, 'outer heading exists');
  assert.equal(heading.tagName, 'HEADER');
  for (const cls of ['postprocess-suite-header', 'collapsible-section-heading', 'collapsible-card-heading']) {
    assert.ok(heading.classList.contains(cls), 'heading has .' + cls);
  }
  assert.equal(elementChildren(heading).length, 1, 'heading holds only the toggle (no badge)');
  const toggle = heading.children[0];
  assert.equal(toggle.tagName, 'BUTTON');
  assert.equal(toggle.getAttribute('type'), 'button');
  assert.ok(toggle.classList.contains('collapsible-section-toggle'));
  assert.equal(toggle.getAttribute('aria-controls'), BODY_ID);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(toggle.getAttribute('aria-label'), 'Collapse ' + CARD_NAME);
  assert.equal(toggle.title, 'Collapse ' + CARD_NAME);
  assertNoInteractiveDescendants(toggle);

  const copy = directChildWithClass(toggle, 'collapsible-section-heading-copy');
  assert.ok(copy, 'heading copy exists');
  assert.equal(elementChildren(copy).length, 3, 'eyebrow, title and subtitle only');
  const eyebrow = copy.querySelector('.postprocess-suite-eyebrow');
  assert.ok(eyebrow, 'eyebrow preserved');
  assert.equal(eyebrow.textContent, 'DISPLAY EFFECTS');
  assert.equal(copy.children[0], eyebrow, 'eyebrow stays first line');
  assert.ok(!eyebrow.hidden);
  const title = copy.querySelector('.card-title');
  assert.ok(title);
  assert.equal(title.textContent, CARD_NAME);
  const subtitle = copy.querySelector('.card-note');
  assert.ok(subtitle);
  assert.equal(subtitle.textContent, SUBTITLE);
  const chevron = toggle.querySelector('.collapsible-section-chevron');
  assert.ok(chevron);
  assert.equal(chevron.textContent, '\u25BE');
  assert.equal(chevron.getAttribute('aria-hidden'), 'true');

  assert.equal(heading.querySelectorAll('.shared-dropdown,input,select,details,summary,.sharpening-card-control,.graphics-card-actions').length, 0,
    'no interactive controls inside heading');
  assert.equal(heading.querySelectorAll('.postprocess-feature-panel,.postprocess-window-panel').length, 0,
    'no feature card or window selector inside heading');

  const body = root.querySelector('#' + BODY_ID);
  assert.ok(body, 'outer body exists');
  assert.equal(body.tagName, 'DIV');
  for (const cls of ['postprocess-suite-body', 'collapsible-card-body']) {
    assert.ok(body.classList.contains(cls), 'body has .' + cls);
  }
  assert.equal(body.hidden, false);
  assert.equal(body.classList.contains('is-hidden'), false);
  assert.equal(root.children.length, 2, 'root holds heading and body only');
  assert.equal(root.children[0], heading);
  assert.equal(root.children[1], body);
  assert.equal(elementChildren(body).length, 2, 'body holds feature grid and window selector');

  const grid = directChildWithClass(body, 'postprocess-feature-grid');
  assert.ok(grid, 'feature grid preserved inside body');
  assert.equal(grid.tagName, 'DIV');
  assert.equal(elementChildren(grid).length, 2, 'grid holds exactly two inner cards');
  const sharpeningCard = directChildWithClass(grid, 'sharpening-card');
  const asrCard = directChildWithClass(grid, 'asr-card');
  assert.ok(sharpeningCard, 'image sharpening card present');
  assert.ok(asrCard, 'ASR card present');
  assert.ok(sharpeningCard.classList.contains('postprocess-feature-panel'));
  assert.ok(asrCard.classList.contains('postprocess-feature-panel'));
  assert.equal(sharpeningCard.querySelector('.card-title')?.textContent, 'Arc Image Sharpening');
  assert.equal(asrCard.querySelector('.card-title')?.textContent, 'Arc Super Resolution (ASR)');
  assert.ok(sharpeningCard.querySelector('.sharpening-card-heading'));
  assert.ok(asrCard.querySelector('.sharpening-card-heading'));
  assert.equal(sharpeningCard.querySelector('.sharpening-card-heading').tagName, 'DIV');
  assert.equal(asrCard.querySelector('.sharpening-card-heading').tagName, 'DIV');

  const windowPanel = directChildWithClass(body, 'postprocess-window-panel');
  assert.ok(windowPanel, 'Scale a game window selector present');
  assert.equal(windowPanel.tagName, 'SECTION');
  assert.equal(windowPanel.querySelector('.card-title')?.textContent, 'Scale a game');
  assert.ok(windowPanel.querySelector('.postprocess-scale'));
  assert.ok(windowPanel.querySelector('.postprocess-stop'));
  assert.ok(windowPanel.querySelector('.postprocess-window-status'));

  for (const selector of [
    '.postprocess-suite-card',
    '.postprocess-suite-header',
    '.postprocess-suite-eyebrow',
    '.postprocess-feature-grid',
    '.sharpening-card',
    '.asr-card',
    '.postprocess-window-panel',
    '.graphics-card',
  ]) {
    assert.ok(root.matches(selector) || root.querySelector(selector), 'selector preserved: ' + selector);
  }

  assertNoInnerCollapse(root, body);
  assert.equal(root.querySelector('[aria-controls]'), toggle);
  assert.deepEqual(env.writes, [], 'build and render never write storage');
});

test('reads persisted collapsed state on every outer build without writing storage', async () => {
  env.reset({ [STORAGE_KEY]: 'true' });
  const collapsedCard = renderCard();
  await settle();

  const body = collapsedCard.querySelector('#' + BODY_ID);
  const toggle = collapsedCard.querySelector('[aria-controls="' + BODY_ID + '"]');
  const heading = directChildWithClass(collapsedCard, 'postprocess-suite-header');
  assert.equal(body.hidden, true);
  assert.equal(body.classList.contains('is-hidden'), true);
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(toggle.getAttribute('aria-label'), 'Expand ' + CARD_NAME);
  assert.equal(toggle.title, 'Expand ' + CARD_NAME);
  assert.equal(toggle.querySelector('.collapsible-section-chevron').textContent, '\u25B8');
  const eyebrow = heading.querySelector('.postprocess-suite-eyebrow');
  assert.ok(eyebrow, 'eyebrow stays in the heading when collapsed');
  assert.equal(eyebrow.textContent, 'DISPLAY EFFECTS');
  assert.equal(heading.textContent.includes(CARD_NAME), true);
  assert.equal(heading.textContent.includes(SUBTITLE), true);
  assert.equal(body.querySelectorAll('.postprocess-feature-panel').length, 2, 'inner cards stay in the hidden body');
  assert.ok(body.querySelector('.postprocess-window-panel'), 'window selector stays in the hidden body');
  assertNoInnerCollapse(collapsedCard, body);
  assert.deepEqual(env.writes, [], 'reading persisted state on build must not write storage');

  // A fresh outer build reads the current stored value again (re-render / view switch / page re-entry).
  env.storageMap.delete(STORAGE_KEY);
  const expandedCard = renderCard();
  await settle();
  const expandedBody = expandedCard.querySelector('#' + BODY_ID);
  const expandedToggle = expandedCard.querySelector('[aria-controls="' + BODY_ID + '"]');
  assert.equal(expandedBody.hidden, false, 'rebuild starts expanded when storage is cleared');
  assert.equal(expandedBody.classList.contains('is-hidden'), false);
  assert.equal(expandedToggle.getAttribute('aria-expanded'), 'true');
  assert.equal(expandedToggle.querySelector('.collapsible-section-chevron').textContent, '\u25BE');

  env.storageMap.set(STORAGE_KEY, 'true');
  const collapsedAgain = renderCard();
  await settle();
  assert.equal(collapsedAgain.querySelector('#' + BODY_ID).hidden, true, 'rebuild starts collapsed when stored collapsed');
  assert.equal(collapsedAgain.querySelector('[aria-controls="' + BODY_ID + '"]').getAttribute('aria-expanded'), 'false');
  assert.deepEqual(env.writes, [], 'all rebuilds stay read-only');
});

test("treats only the exact stored string 'true' as collapsed", async () => {
  for (const stored of ['TRUE', '1', 'yes', 'false']) {
    env.reset({ [STORAGE_KEY]: stored });
    const card = renderCard();
    await settle();
    const body = card.querySelector('#' + BODY_ID);
    const toggle = card.querySelector('[aria-controls="' + BODY_ID + '"]');
    assert.equal(body.hidden, false, 'stored value ' + stored + ' keeps the card expanded');
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.deepEqual(env.writes, []);
  }
});

test('registry id graphicsDisplayEffects owns the exact key and body id', () => {
  assert.equal(CARD_COLLAPSE_REGISTRY[CARD_ID].storageKey, STORAGE_KEY);
  assert.equal(CARD_COLLAPSE_REGISTRY[CARD_ID].bodyId, BODY_ID);
});

test('toggling collapses in place with instant persistence and never rebuilds inner content or discards drafts', async () => {
  env.reset();
  let states = [];
  const root = renderCard({ onStateChange: (state) => { states.push(state); } });
  await settle();

  const heading = directChildWithClass(root, 'postprocess-suite-header');
  const toggle = heading.querySelector('[aria-controls="' + BODY_ID + '"]');
  const body = root.querySelector('#' + BODY_ID);
  const grid = body.querySelector('.postprocess-feature-grid');
  const sharpeningCard = body.querySelector('.sharpening-card');
  const asrCard = body.querySelector('.asr-card');
  const windowPanel = body.querySelector('.postprocess-window-panel');
  const windowStatus = windowPanel.querySelector('.postprocess-window-status');
  const slider = sharpeningCard.querySelector('.graphics-slider');
  const valueText = sharpeningCard.querySelector('.sharpening-value');
  const resetButton = sharpeningCard.querySelectorAll('.graphics-card-actions button')[1];
  assert.ok(slider, 'sharpening slider renders');
  assert.ok(valueText, 'sharpening value renders');
  assert.ok(resetButton, 'inner Render button renders');
  assert.equal(valueText.textContent, '50%');
  assert.deepEqual(env.writes, []);

  // Draft edit through the existing slider handler.
  slider.value = '77';
  fire(slider, 'input', { target: slider });
  assert.equal(valueText.textContent, '77%');
  assert.equal(slider.getAttribute('aria-valuetext'), '77%');
  assert.equal(states.at(-1)?.dirty, true, 'draft change still notifies the graphics apply path');
  assert.deepEqual(env.writes, []);

  // Settings push re-renders the INNER sharpening card and adds the external-change note.
  env.apiState.sharpening = baseSharpeningState({ value: { enabled: true, percentage: 60 } });
  env.emitSettings({
    kind: 'sharpening',
    revision: 1,
    state: baseSharpeningState({ value: { enabled: true, percentage: 60 } }),
  });
  const externalNote = sharpeningCard.querySelector('.settings-sync-status');
  assert.ok(externalNote, 'external-change note renders after a conflicting settings push');
  assert.match(externalNote.textContent, /Saved settings changed in the other window/);
  assert.equal(sharpeningCard.querySelector('.sharpening-value').textContent, '77%', 'draft survives inner re-render');
  assert.equal(sharpeningCard, body.querySelector('.sharpening-card'), 'inner card instance reused');
  assert.equal(asrCard, body.querySelector('.asr-card'));
  assert.equal(windowPanel, body.querySelector('.postprocess-window-panel'));
  assert.equal(grid, body.querySelector('.postprocess-feature-grid'));
  assert.equal(body, root.querySelector('#' + BODY_ID));

  // Status push updates the window status line in place without rebuilding the outer card.
  const statusText = 'Paused while unfocused.';
  env.emitStatus({
    active: true,
    sharpeningActive: true,
    asrActive: false,
    mode: 'sharpening',
    reason: statusText,
    selection: { phase: 'selected', secondsRemaining: 0, targetName: 'Game' },
  });
  assert.equal(windowStatus.textContent, statusText);
  assert.equal(windowPanel.querySelector('.postprocess-window-status'), windowStatus);
  assert.equal(root.querySelector('#' + BODY_ID), body);
  assert.equal(heading.querySelector('[aria-controls="' + BODY_ID + '"]'), toggle);

  // Select handlers stay wired: flip ASR Off -> On through the real dropdown.
  const asrSelect = asrCard.querySelector('[role="combobox"]');
  assert.ok(asrSelect, 'ASR dropdown preserved');
  assert.equal(asrSelect.dataset.value, 'off');
  asrSelect.click();
  const openMenu = elementChildren(env.document.body).find((child) => child.classList.contains('shared-dropdown-menu') && !child.hidden);
  assert.ok(openMenu, 'ASR dropdown menu opens');
  const onOption = openMenu.querySelector('[role="option"][data-value="on"]');
  assert.ok(onOption, 'ASR On option present');
  onOption.click();
  assert.equal(asrSelect.dataset.value, 'on');
  assert.equal(asrSelect.parentNode, asrCard.querySelector('.sharpening-card-control'), 'closed menu returns to its trigger');

  const sharpeningSelect = sharpeningCard.querySelector('[role="combobox"]');
  assert.ok(sharpeningSelect, 'sharpening dropdown preserved');
  const saveButton = sharpeningCard.querySelector('.graphics-card-actions .btn-primary');
  const resetButtonAfterPush = sharpeningCard.querySelectorAll('.graphics-card-actions button')[1];
  const sliderAfterPush = sharpeningCard.querySelector('.graphics-slider');
  const valueTextAfterPush = sharpeningCard.querySelector('.sharpening-value');
  assert.ok(saveButton);
  assert.ok(resetButtonAfterPush);
  assert.ok(sliderAfterPush);
  const statesBeforeToggle = states.length;

  // Collapse the outer card: the shared animated mode persists first and,
  // under reduced motion, settles the whole body hidden in the same tick.
  toggle.click();
  assert.deepEqual(env.writes, [[STORAGE_KEY, 'true']]);
  assert.equal(body.hidden, true);
  assert.equal(body.classList.contains('is-hidden'), true);
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(toggle.getAttribute('aria-label'), 'Expand ' + CARD_NAME);
  assert.equal(toggle.title, 'Expand ' + CARD_NAME);
  assert.equal(toggle.querySelector('.collapsible-section-chevron').textContent, '\u25B8');
  assert.equal(states.length, statesBeforeToggle, 'toggling never rebuilds or re-notifies state');

  // No rebuild, no lost inner nodes, draft, external note, select state or reset button.
  assert.equal(root.querySelector('#' + BODY_ID), body);
  assert.equal(heading.querySelector('[aria-controls="' + BODY_ID + '"]'), toggle);
  assert.equal(body.querySelector('.postprocess-feature-grid'), grid);
  assert.equal(body.querySelector('.sharpening-card'), sharpeningCard);
  assert.equal(body.querySelector('.asr-card'), asrCard);
  assert.equal(body.querySelector('.postprocess-window-panel'), windowPanel);
  assert.equal(windowPanel.querySelector('.postprocess-window-status'), windowStatus);
  assert.equal(windowStatus.textContent, statusText);
  assert.equal(sharpeningCard.querySelector('.graphics-slider'), sliderAfterPush);
  assert.equal(sharpeningCard.querySelector('.sharpening-value'), valueTextAfterPush);
  assert.equal(valueTextAfterPush.textContent, '77%');
  assert.equal(sharpeningCard.querySelector('.settings-sync-status'), externalNote);
  assert.equal(sharpeningCard.querySelector('[role="combobox"]'), sharpeningSelect);
  assert.equal(asrSelect.dataset.value, 'on', 'ASR draft selection survives outer collapse');
  assert.equal(sharpeningCard.querySelector('.graphics-card-actions .btn-primary'), saveButton);
  assert.equal(sharpeningCard.querySelectorAll('.graphics-card-actions button')[1], resetButtonAfterPush);
  assert.equal(body.querySelectorAll('.postprocess-feature-panel').length, 2);

  // Expand again: visibility returns in place, persisted false, draft still intact.
  toggle.click();
  assert.deepEqual(env.writes, [[STORAGE_KEY, 'true'], [STORAGE_KEY, 'false']]);
  assert.equal(body.hidden, false);
  assert.equal(body.classList.contains('is-hidden'), false);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(toggle.getAttribute('aria-label'), 'Collapse ' + CARD_NAME);
  assert.equal(toggle.title, 'Collapse ' + CARD_NAME);
  assert.equal(toggle.querySelector('.collapsible-section-chevron').textContent, '\u25BE');
  assert.equal(root.querySelector('#' + BODY_ID), body);
  assert.equal(body.querySelector('.sharpening-card'), sharpeningCard);
  assert.equal(body.querySelector('.asr-card'), asrCard);
  assert.equal(body.querySelector('.postprocess-window-panel'), windowPanel);
  assert.equal(sharpeningCard.querySelector('.sharpening-value').textContent, '77%');
  assert.equal(sharpeningCard.querySelector('.settings-sync-status'), externalNote);
  assert.equal(sharpeningCard.querySelector('.graphics-slider'), sliderAfterPush);
  assert.equal(sharpeningCard.querySelector('.graphics-card-actions .btn-primary'), saveButton);
  assert.equal(sharpeningCard.querySelectorAll('.graphics-card-actions button')[1], resetButtonAfterPush);
  assert.equal(asrSelect.dataset.value, 'on');

  // Slider handler still works after the outer round trip.
  const currentSlider = sharpeningCard.querySelector('.graphics-slider');
  currentSlider.value = '64';
  fire(currentSlider, 'input', { target: currentSlider });
  assert.equal(sharpeningCard.querySelector('.sharpening-value').textContent, '64%');
  assert.equal(currentSlider.getAttribute('aria-valuetext'), '64%');
  assert.deepEqual(env.writes, [[STORAGE_KEY, 'true'], [STORAGE_KEY, 'false']], 'draft edits never write collapse storage');
});

test('outer collapse runs the shared animated mode and restores hidden only at rest', async () => {
  env.reset();
  env.setReducedMotion(false);
  try {
    const root = renderCard();
    await settle();
    const body = root.querySelector('#' + BODY_ID);
    const toggle = root.querySelector('[aria-controls="' + BODY_ID + '"]');
    const chevron = toggle.querySelector('.collapsible-section-chevron');
    const settleHeight = () => fire(body, 'transitionend', { target: body, propertyName: 'height' });

    toggle.click();
    assert.deepEqual(env.writes, [[STORAGE_KEY, 'true']]);
    assert.equal(body.hidden, false, 'hidden lifts while the height transition runs');
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.classList.contains('is-collapsed'), true);
    assert.equal(body.style.height, '0px');
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(chevron.textContent, '▸');
    settleHeight();
    assert.equal(body.hidden, true);
    assert.equal(body.classList.contains('is-hidden'), true);
    assert.equal(body.style.height, '');

    toggle.click();
    assert.deepEqual(env.writes, [[STORAGE_KEY, 'true'], [STORAGE_KEY, 'false']]);
    assert.equal(body.hidden, false);
    assert.equal(body.classList.contains('is-collapsed'), false);
    assert.equal(body.style.height, '320px');
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(chevron.textContent, '▾');
    settleHeight();
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.style.height, '');
  } finally {
    env.setReducedMotion(true);
  }
});

test('status and settings pushes preserve the outer collapse state and never write storage', async () => {
  env.reset({ [STORAGE_KEY]: 'true' });
  const root = renderCard();
  await settle();
  const body = root.querySelector('#' + BODY_ID);
  const toggle = root.querySelector('[aria-controls="' + BODY_ID + '"]');
  assert.equal(body.hidden, true);
  assert.deepEqual(env.writes, []);

  env.emitStatus({
    active: false,
    sharpeningActive: false,
    asrActive: false,
    mode: 'sharpening',
    reason: 'Waiting for a game window.',
    selection: { phase: 'idle', secondsRemaining: 0, targetName: null },
  });
  assert.equal(body.querySelector('.postprocess-window-status').textContent, 'Waiting for a game window.');
  assert.equal(body.hidden, true, 'status push does not expand the card');
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');

  env.apiState.sharpening = baseSharpeningState({ value: { enabled: true, percentage: 80 } });
  env.emitSettings({
    kind: 'sharpening',
    revision: 1,
    state: baseSharpeningState({ value: { enabled: true, percentage: 80 } }),
  });
  assert.equal(body.querySelector('.sharpening-value').textContent, '80%');
  assert.equal(body.hidden, true, 'settings push does not expand the card');
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(toggle.querySelector('.collapsible-section-chevron').textContent, '\u25B8');
  assert.equal(root.querySelector('#' + BODY_ID), body);
  assert.equal(root.querySelector('[aria-controls="' + BODY_ID + '"]'), toggle);
  assert.deepEqual(env.writes, [], 'status/settings pushes never write storage');

  toggle.click();
  assert.equal(body.hidden, false);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.deepEqual(env.writes, [[STORAGE_KEY, 'false']]);
});

test('source pins outer-only collapse wiring, preserved selectors, and untouched graphics page', () => {
  const sharpeningSource = readFileSync(new URL('./sharpening.ts', import.meta.url), 'utf8');
  const graphicsSource = readFileSync(new URL('../pages/graphics.ts', import.meta.url), 'utf8');
  const stylesSource = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');

  assert.equal((sharpeningSource.match(/collapsibleSectionToggleButton\(/g) ?? []).length, 1, 'exactly one collapse toggle in sharpening.ts');
  assert.equal((sharpeningSource.match(/collapsibleSectionBody\(/g) ?? []).length, 1, 'exactly one collapse body in sharpening.ts');
  assert.equal((sharpeningSource.match(/setCollapsibleSectionCollapsed\(/g) ?? []).length, 1, 'exactly one outer setter in sharpening.ts');
  assert.equal((sharpeningSource.match(/readCardCollapsed\(/g) ?? []).length, 1, 'exactly one persisted read in sharpening.ts');
  assert.equal((sharpeningSource.match(/writeCardCollapsed\(/g) ?? []).length, 1, 'exactly one persisted write in sharpening.ts');
  assert.match(sharpeningSource, /readCardCollapsed\('graphicsDisplayEffects'\)/);
  assert.match(sharpeningSource, /writeCardCollapsed\('graphicsDisplayEffects'/);
  assert.match(sharpeningSource, /mode: 'animated'/);
  assert.match(sharpeningSource, /animate: true/);
  assert.match(sharpeningSource, /hiddenAtRest: true/);
  assert.match(sharpeningSource, /persist: \(\) => writeCardCollapsed\('graphicsDisplayEffects'/);
  assert.match(sharpeningSource, /postprocess-suite-card collapsible-card/);
  assert.match(sharpeningSource, /postprocess-suite-header collapsible-section-heading collapsible-card-heading/);
  assert.match(sharpeningSource, /postprocess-suite-body collapsible-card-body/);
  assert.match(sharpeningSource, /graphics-display-effects-collapse-body/);
  assert.match(sharpeningSource, /DISPLAY EFFECTS/);
  assert.match(sharpeningSource, /Choose your effects\. Then press Scale to apply them to a game\./);

  assert.match(graphicsSource, /import \{ renderScreenPostprocessCard \} from '\.\.\/components\/sharpening\.ts';/);
  assert.match(graphicsSource, /renderScreenPostprocessCard\(/);
  assert.equal(/graphicsDisplayEffects|displayEffectsCollapsed|collapsible-card|collapsibleSection/.test(graphicsSource), false,
    'pages/graphics.ts was not involved in the collapse slice');

  for (const selector of [
    '.collapsible-card.postprocess-suite-card',
    '.postprocess-suite-header',
    '.postprocess-suite-eyebrow',
    '.postprocess-feature-grid',
    '.postprocess-window-panel',
    '.collapsible-card-heading',
    '.collapsible-card-body',
  ]) {
    assert.ok(stylesSource.includes(selector), 'shared/page CSS selector remains: ' + selector);
  }
});
